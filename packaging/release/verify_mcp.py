"""Check the desktop's built-in MCP server without a client installation or library."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile


def verify(executable):
    request = {
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {},
                   "clientInfo": {"name": "Sonafolio packaging check", "version": "1"}},
    }
    with tempfile.TemporaryDirectory() as root:
        output = subprocess.check_output(
            [Path(executable).resolve(), "--mcp", "--storage-root", root],
            input=json.dumps(request) + "\n", text=True, timeout=30, cwd=root,
        )
    response = json.loads(output)
    if response["id"] != 1 or response["result"]["serverInfo"]["name"] != "Sonafolio":
        raise ValueError("Unexpected MCP initialize response")
    print("Built-in MCP stdio handshake passed")


if __name__ == "__main__":
    verify(sys.argv[1])
