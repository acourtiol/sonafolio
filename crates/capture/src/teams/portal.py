"""One private ScreenCast session. Only the recorder process receives BGRA frames."""
import os
import struct
import sys
import uuid

import gi
gi.require_version("Gst", "1.0")
from gi.repository import Gio, GLib, Gst

Gst.init(None)
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
service = "org.freedesktop.portal.Desktop"
desktop = "/org/freedesktop/portal/desktop"
interface = "org.freedesktop.portal.ScreenCast"
variant = GLib.Variant


def request(method, signature, *args, **options):
    token = "sona" + uuid.uuid4().hex
    options["handle_token"] = variant("s", token)
    sender = bus.get_unique_name()[1:].replace(".", "_")
    path = f"{desktop}/request/{sender}/{token}"
    result = []
    loop = GLib.MainLoop()

    def received(connection, sender, path, interface, signal, parameters):
        result.extend(parameters.unpack())
        loop.quit()

    sub = bus.signal_subscribe(service, "org.freedesktop.portal.Request", "Response",
                               path, None, Gio.DBusSignalFlags.NONE, received)
    try:
        reply = bus.call_sync(service, desktop, interface, method,
                              variant(signature, (*args, options)), None,
                              Gio.DBusCallFlags.NONE, 10000, None)
        if reply.unpack()[0] != path:
            raise RuntimeError("Unexpected portal request path")
        loop.run()
        if result[0]:
            raise RuntimeError("Window selection cancelled or unavailable")
        return result[1]
    finally:
        bus.signal_unsubscribe(sub)


session = request("CreateSession", "(a{sv})",
                  session_handle_token=variant("s", "sona" + uuid.uuid4().hex))["session_handle"]
request("SelectSources", "(oa{sv})", session, types=variant("u", 2),
        multiple=variant("b", False))
streams = request("Start", "(osa{sv})", session, "")["streams"]
if len(streams) != 1 or streams[0][1].get("source_type", 2) != 2:
    raise RuntimeError("Only one application window can be captured")
reply, fds = bus.call_with_unix_fd_list_sync(
    service, desktop, interface, "OpenPipeWireRemote", variant("(oa{sv})", (session, {})),
    None, Gio.DBusCallFlags.NONE, 10000, None, None)
fd = fds.get(reply.unpack()[0])
pipeline = Gst.parse_launch(
    f"pipewiresrc fd={fd} path={int(streams[0][0])} ! videoconvert ! video/x-raw,format=BGRA "
    "! appsink name=frames max-buffers=1 drop=true sync=false")
sink = pipeline.get_by_name("frames")
pipeline.set_state(Gst.State.PLAYING)
out = sys.stdout.buffer
try:
    out.write(b"OK")
    out.flush()
    while sys.stdin.buffer.read(1):
        sample = sink.emit("try-pull-sample", Gst.SECOND)
        if sample is None:
            if pipeline.get_bus().pop_filtered(Gst.MessageType.ERROR | Gst.MessageType.EOS):
                break
            out.write(bytes(8))
        else:
            caps = sample.get_caps().get_structure(0)
            w, h = caps.get_value("width"), caps.get_value("height")
            buf = sample.get_buffer()
            if w * h > 33554432 or buf.get_size() != w * h * 4:
                break
            out.write(struct.pack("<II", w, h))
            out.write(buf.extract_dup(0, buf.get_size()))
        out.flush()
finally:
    pipeline.set_state(Gst.State.NULL)
    os.close(fd)
