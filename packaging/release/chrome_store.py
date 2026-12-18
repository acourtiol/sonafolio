"""Validate release artifacts and submit the existing Chrome Web Store item."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import HTTPRedirectHandler, Request, build_opener
from zipfile import ZipFile

ITEM_ID = "jodonfefojmdoekjifpnnmeickfflhkh"
BUNDLED_ID = "dpcehelioamjefefinbbbmmglebpobae"
API = "https://chromewebstore.googleapis.com"
ACTIVE_SUBMISSION = {"PENDING_REVIEW", "STAGED"}


def version_tuple(value):
    if not isinstance(value, str) or not re.fullmatch(r"(?:0|[1-9][0-9]{0,4})(?:\.(?:0|[1-9][0-9]{0,4})){0,3}", value):
        raise ValueError(f"Invalid extension version {value!r}")
    parts = tuple(map(int, value.split(".")))
    if not any(parts) or any(part > 65535 for part in parts):
        raise ValueError(f"Invalid extension version {value!r}")
    return parts + (0,) * (4 - len(parts))


def check_package(path, tag=None):
    if not 0 < path.stat().st_size <= 16 * 1024 * 1024:
        raise ValueError("Unexpected Chrome release archive size")
    with ZipFile(path) as archive:
        if archive.namelist().count("manifest.json") != 1 or archive.testzip() is not None:
            raise ValueError("Invalid Chrome release archive")
        manifest = json.loads(archive.read("manifest.json"))
    version = manifest["version"]
    version_tuple(version)
    if manifest.get("manifest_version") != 3 or "key" in manifest:
        raise ValueError("Expected the keyless Manifest V3 Store package")
    if tag is not None and tag != f"chrome-v{version}":
        raise ValueError(f"Use chrome-v{version} for this extension version")
    return version


def check_host(path, store_id):
    if not re.fullmatch(r"[a-p]{32}", store_id):
        raise ValueError("Invalid expected Store origin")
    with tempfile.TemporaryDirectory() as directory:
        manifest = Path(directory) / "host.json"
        subprocess.run([path.resolve(), "--write-manifest", manifest], check=True, timeout=30)
        value = json.loads(manifest.read_bytes())
        if path.suffix == ".AppImage" and value.get("path") != str(path.resolve()):
            raise ValueError("Chrome registration points inside a temporary AppImage mount")
        allowed = {f"chrome-extension://{store_id}/"}
        origins = value["allowed_origins"]
        if (value.get("name") != "ai.sonafolio.meeting" or value.get("type") != "stdio"
                or set(origins) != allowed or len(origins) != len(allowed)):
            raise ValueError("The native host did not produce the expected exact Chrome allowlist")
    # Exercise inherited pipes, including the GUI subsystem on Windows. The
    # invalid companion command cannot start a real meeting or launch the GUI.
    payload = b'{"companion":1,"kind":"invalid"}'
    frame = len(payload).to_bytes(4, "little") + payload
    for origin in [store_id, BUNDLED_ID]:
        result = subprocess.run([path.resolve(), f"chrome-extension://{origin}/"],
                                input=frame, capture_output=True, check=True, timeout=15)
        if origin == BUNDLED_ID:
            if result.stdout:
                raise ValueError("Unpacked extension origin accepted by production host")
        else:
            reply = result.stdout
            if len(reply) < 5 or int.from_bytes(reply[:4], "little") != len(reply) - 4 or json.loads(reply[4:]).get("ok") is not False:
                raise ValueError("Native host protocol framing check failed")
    print("Desktop host, protocol framing and exact Chrome origin verified.")


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


class Store:
    def __init__(self, publisher, token):
        if not publisher or not re.fullmatch(r"[A-Za-z0-9_-]+", publisher):
            raise ValueError("Configure the Chrome Web Store publisher ID")
        if not token:
            raise ValueError("Chrome Web Store authentication did not return an access token")
        self.name = f"publishers/{publisher}/items/{ITEM_ID}"
        self.token = token
        self.opener = build_opener(NoRedirect())

    def request(self, operation, body=None, upload=False):
        prefix = "/upload" if upload else ""
        query = "?uploadType=media" if upload else ""
        url = f"{API}{prefix}/v2/{self.name}:{operation}{query}"
        headers = {"Authorization": f"Bearer {self.token}", "Accept": "application/json"}
        if upload:
            headers["Content-Type"] = "application/zip"
        elif body is not None:
            headers["Content-Type"] = "application/json"
        request = Request(url, data=body, headers=headers)
        try:
            with self.opener.open(request, timeout=90) as response:
                value = json.load(response)
        except HTTPError as error:
            raise RuntimeError(f"Chrome Web Store {operation} returned HTTP {error.code}. Check the item in the Developer Dashboard.") from None
        except (URLError, TimeoutError, ValueError):
            raise RuntimeError(f"Chrome Web Store {operation} did not return a valid response. Check the item before retrying.") from None
        if not isinstance(value, dict) or value.get("name") != self.name or value.get("itemId", ITEM_ID) != ITEM_ID:
            raise RuntimeError(f"Chrome Web Store {operation} returned an unexpected item")
        return value

    def status(self):
        return self.request("fetchStatus")

    def publish(self, version):
        result = self.request("publish", json.dumps({
            "publishType": "DEFAULT_PUBLISH",
            "skipReview": False,
        }).encode())
        state = result.get("state")
        if state not in {"PENDING_REVIEW", "PUBLISHED"}:
            raise RuntimeError(f"Chrome Web Store did not accept automatic publication ({state or 'unknown'}). Check the Developer Dashboard.")
        return f"Submitted {version} to the Chrome Web Store ({state})"

    def submit(self, path, version, sleep=time.sleep):
        selected = version_tuple(version)
        status = self.status()
        if status.get("takenDown") or status.get("warned"):
            raise RuntimeError("The Chrome Web Store item has a policy warning or takedown. Check the Developer Dashboard.")
        published = status.get("publishedItemRevisionStatus") or {}
        submitted = status.get("submittedItemRevisionStatus") or {}

        def versions(revision):
            return {version_tuple(channel["crxVersion"]) for channel in revision.get("distributionChannels", [])}

        if selected in versions(published):
            if published.get("state") == "PUBLISHED_TO_TESTERS":
                raise RuntimeError("This Store revision is published only to testers. Check the item's distribution settings.")
            if published.get("state") != "PUBLISHED":
                raise RuntimeError("The Store returned an unexpected published revision state. Check the Developer Dashboard.")
            return "Version already published"
        if submitted.get("state") in ACTIVE_SUBMISSION:
            if selected in versions(submitted):
                if submitted["state"] == "STAGED":
                    raise RuntimeError("The matching revision is staged in the Store. Verify the draft before publishing it in the Developer Dashboard.")
                return f"Version already submitted ({submitted['state']})"
            raise RuntimeError("The Store is already reviewing or staging a different revision")
        if selected in versions(submitted) and submitted.get("state") == "REJECTED":
            raise RuntimeError("The Store rejected this version. Review the decision in the Developer Dashboard.")
        if any(existing > selected for existing in versions(published) | versions(submitted)):
            raise RuntimeError("The Store has a newer published or submitted version")
        if status.get("lastAsyncUploadState") == "IN_PROGRESS":
            raise RuntimeError("Another Store upload is still processing")

        uploaded = self.request("upload", path.read_bytes(), upload=True)
        state = uploaded.get("uploadState")
        if state == "IN_PROGRESS":
            # The async response omits crxVersion. This status tracks our upload
            # while the publishing workflow serializes mutations for this item.
            for _ in range(24):
                sleep(5)
                state = self.status().get("lastAsyncUploadState")
                if state in {"SUCCEEDED", "FAILED"}:
                    break
        elif state == "SUCCEEDED" and uploaded.get("crxVersion") != version:
            raise RuntimeError("The Store reported a different uploaded version")
        if state != "SUCCEEDED":
            raise RuntimeError(f"Chrome Web Store upload did not succeed ({state or 'unknown'})")

        return self.publish(version)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    for name in ("check-package", "submit"):
        command = sub.add_parser(name)
        command.add_argument("archive", type=Path)
        command.add_argument("--tag", required=name == "submit")
    command = sub.add_parser("check-host")
    command.add_argument("binary", type=Path)
    command.add_argument("--store-id", default=os.environ.get("SONAFOLIO_CHROME_STORE_ID") or ITEM_ID)
    sub.add_parser("check-access")
    args = parser.parse_args()
    try:
        if args.command == "check-host":
            check_host(args.binary, args.store_id)
        elif args.command == "check-package":
            print(check_package(args.archive, args.tag))
        else:
            store = Store(os.environ.get("CHROME_WEB_STORE_PUBLISHER_ID"), os.environ.get("CHROME_WEB_STORE_ACCESS_TOKEN"))
            if args.command == "check-access":
                store.status()
                print(f"Chrome Web Store read access verified for {ITEM_ID}.")
            else:
                print(store.submit(args.archive, check_package(args.archive, args.tag)))
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
