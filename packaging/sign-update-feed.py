"""Sign one generated Velopack feed with the private Ed25519 release key using OpenSSL 3."""
import argparse
import re
import subprocess
import tempfile
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--key", required=True, type=Path, help="Local Ed25519 private key")
    parser.add_argument("--feed", type=Path, help="Velopack releases.<channel>.json")
    parser.add_argument("--desktop", type=Path, help="Verify the key against the compiled desktop before signing")
    parser.add_argument("--show-public-key", action="store_true", help="Print the build-time verification key")
    options = parser.parse_args()
    public = subprocess.check_output(["openssl", "pkey", "-in", options.key, "-pubout", "-outform", "DER"])
    ed25519_prefix = bytes.fromhex("302a300506032b6570032100")
    if len(public) != len(ed25519_prefix) + 32 or not public.startswith(ed25519_prefix):
        parser.error("Choose an Ed25519 signing key")
    if options.desktop:
        subprocess.run([str(options.desktop.resolve()), "--verify-update-key", public[-32:].hex()], check=True)
    if options.show_public_key:
        print(public[-32:].hex())
    if options.feed is None:
        if options.show_public_key:
            return
        parser.error("Choose the update feed to sign")
    feed = options.feed
    if not re.fullmatch(r"releases\.[A-Za-z0-9.-]+\.json", feed.name):
        parser.error("Expected a Velopack releases.<channel>.json file")
    with tempfile.TemporaryDirectory(dir=feed.parent) as temp:
        payload = Path(temp) / "message"
        payload.write_bytes(b"Sonafolio updates v1\n" + feed.name.encode("ascii") + b"\n" + feed.read_bytes())
        signature = Path(temp) / "signature"
        subprocess.run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", options.key,
                        "-in", payload, "-out", signature], check=True)
        signature.replace(feed.with_suffix(".json.sig"))


if __name__ == "__main__":
    main()
