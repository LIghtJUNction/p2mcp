#!/usr/bin/env python3
"""Fetch the openly licensed display face; CJK and monospace use system fonts."""
from pathlib import Path
from urllib.request import urlopen

root=Path(__file__).resolve().parent/'fonts'
root.mkdir(exist_ok=True)
for name,url in {
    'SpaceGrotesk.ttf':'https://raw.githubusercontent.com/google/fonts/main/ofl/spacegrotesk/SpaceGrotesk%5Bwght%5D.ttf',
    'SpaceGrotesk-LICENSE.txt':'https://raw.githubusercontent.com/google/fonts/main/ofl/spacegrotesk/OFL.txt',
}.items():
    with urlopen(url,timeout=30) as response:
        (root/name).write_bytes(response.read())
    print(root/name)
