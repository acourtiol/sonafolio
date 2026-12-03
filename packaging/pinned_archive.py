"""Content-addressed archive downloads for native runtime packaging."""
import hashlib
from pathlib import Path
import tempfile
import urllib.request


def verified_archive(asset, cache):
    path = cache / asset['file']
    if path.is_file() and path.stat().st_size == asset['bytes']:
        with path.open('rb') as current:
            if hashlib.file_digest(current, 'sha256').hexdigest() == asset['sha256']:
                return path
    with tempfile.NamedTemporaryFile(dir=cache, delete=False) as out:
        temporary = Path(out.name)
    try:
        digest = hashlib.sha256()
        size = 0
        with urllib.request.urlopen(asset['url'], timeout=120) as response, temporary.open('wb') as out:
            while block := response.read(1024 * 1024):
                size += len(block)
                if size > asset['bytes']:
                    raise ValueError(f"Oversized download for {asset['file']}")
                digest.update(block)
                out.write(block)
        if size != asset['bytes'] or digest.hexdigest() != asset['sha256']:
            raise ValueError(f"Checksum mismatch for {asset['file']}")
        temporary.replace(path)
        return path
    finally:
        temporary.unlink(missing_ok=True)
