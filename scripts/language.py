"""Convert a local CC-CEDICT archive into an optional offline glossary. No network."""

import argparse
import os
import re
import sqlite3
import tempfile
import zipfile
from pathlib import Path


def terms(raw):
    for row in raw:
        found = re.match(
            r"^\S+ ([\u3400-\u9fff]{2,6}) \[.+?\] /(.{2,640})/$",
            row.decode("utf8").strip(),
        )
        if not found:
            continue
        word, definitions = found.groups()
        for gl in re.split(r"[/;]", definitions):
            domain = bool(
                re.search(
                    r"\((?:computing|computer(?: networking| science)?|internet|programming|software|electronics|networking)\)",
                    gl,
                    re.I,
                )
            )
            en = re.sub(r"\([^()]*\)", " ", gl).strip().lower().replace("-", " ")
            en = " ".join(re.sub(r"^(?:a |an |the |to be |to )", "", en).split())
            pattern = r"[a-z]{3,24}(?: [a-z]{3,24}){0,2}" if domain else r"[a-z]{3,24}"
            if re.fullmatch(pattern, en) and COMMON.isdisjoint(en.split()):
                yield (word, en, int(domain))


COMMON = set(
    "the this when must then like maybe another that has not can cannot may other others will should would shall never use new old way one before after first over under end different usually give more still just even less many both who also these take need same along alone problem only keep have behind some into where about much with without there how such also and for later".split()
)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--input", type=Path, required=True)
    p.add_argument("--home", type=Path, required=True)
    args = p.parse_args()
    os.umask(0o077)
    h = args.home
    if not h.is_dir() or h.is_symlink() or h.stat().st_mode & 0o077:
        p.error("choose a private MemoryBridge directory")
    if not args.input.is_file() or args.input.stat().st_size > 32 * 1024 * 1024:
        p.error("provide a local CC-CEDICT ZIP up to 32 MiB")
    dest = h / "language.sqlite"
    if dest.is_symlink() or dest.exists():
        p.error("output already exists")
    with tempfile.TemporaryDirectory(dir=h) as work:
        out = Path(work) / "language.sqlite"
        db = sqlite3.connect(out)
        try:
            with zipfile.ZipFile(args.input) as archive:
                f = archive.getinfo("cedict_ts.u8")
                if f.file_size > 32 * 1024 * 1024:
                    p.error("glossary too large")
                db.execute(
                    "CREATE TABLE dictionary(zh TEXT,en TEXT,technical INTEGER NOT NULL,PRIMARY KEY(zh,en)) WITHOUT ROWID"
                )
                with archive.open(f) as data:
                    db.executemany(
                        "INSERT INTO dictionary VALUES(?,?,?) ON CONFLICT(zh,en) DO UPDATE SET technical=max(technical,excluded.technical)",
                        terms(data),
                    )
            n = db.execute("SELECT count(*) FROM dictionary").fetchone()[0]
            if not n:
                p.error("empty dictionary")
            db.execute("PRAGMA user_version=1")
            db.commit()
        finally:
            db.close()
        os.link(out, dest)
    print(
        f"{n} lexical entries. Local source CC-CEDICT, CC BY-SA 4.0. https://www.mdbg.net/chinese/dictionary?page=cc-cedict"
    )


if __name__ == "__main__":
    main()
