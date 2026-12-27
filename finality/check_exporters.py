#!/usr/bin/env python3
"""Fails when the compiled exporters in a folder do not belong to this checkout's sources.

    python3 finality/check_exporters.py exporters

Computes the key of crates/horizon-prepare/src/exporters.rs (`key`), which players' preparation compares too: with
another one it would need a Java compiler.
"""
import hashlib
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
COMPILER = ROOT / 'crates/horizon-prepare/src/exporters.rs'
SOURCES = ROOT / 'mods/horizon/src/test/java/dev/horizonlab/parity'


def key():
    compiler = COMPILER.read_bytes().replace(b'\r', b'')
    digest = hashlib.sha256(re.search(rb'const SETTINGS: &str = "([^"]*)"', compiler)[1])
    digest.update(compiler)
    # By name as text: Windows' own paths sort without regard to case.
    for path in [*sorted(SOURCES.rglob('*.java'), key=Path.as_posix), ROOT / 'research-lock.json']:
        data = path.read_bytes().replace(b'\r', b'')
        digest.update(f'{path.relative_to(ROOT).as_posix()}\0{len(data)}\0'.encode() + data)
    return digest.hexdigest()


def main():
    folder = Path(sys.argv[1])
    manifest = json.loads((folder / 'manifest.json').read_text())
    if manifest['key'] != key():
        sys.exit('The compiled exporters are for other sources: compile them again '
                 '(finality/docs/installing.md, "Publishing a release").')
    for name, digest in manifest['classes'].items():
        if hashlib.sha256((folder / name).read_bytes()).hexdigest() != digest:
            sys.exit(f'{name} is damaged.')
    print(f"{len(manifest['classes'])} compiled exporters belong to these sources")


if __name__ == '__main__':
    main()
