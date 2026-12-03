"""Build a desktop pilot with a registered Google native client."""
import json
import os
from pathlib import Path
import subprocess
import sys


def main(args):
    if len(args) < 2:
        raise SystemExit("Usage: with-google-client.py DESKTOP_CLIENT.json COMMAND [ARG ...]")
    try:
        config = json.loads(Path(args[0]).read_bytes())["installed"]
        client_id, client_secret = config["client_id"], config["client_secret"]
        if not client_id.endswith(".apps.googleusercontent.com") or not client_secret.strip():
            raise ValueError()
    except (OSError, KeyError, TypeError, ValueError, AttributeError):
        raise SystemExit("Supply a Google OAuth Desktop app client JSON file.") from None
    env = os.environ.copy()
    env.update(LOCALSCRIBE_GOOGLE_CLIENT_ID=client_id, LOCALSCRIBE_GOOGLE_CLIENT_SECRET=client_secret)
    return subprocess.call(args[1:], env=env)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
