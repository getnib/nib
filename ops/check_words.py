#!/usr/bin/env python3
"""Keeps private words out of this public repository:  python3 ops/check_words.py

Looks at every tracked file, and at the text, authors and changes of every commit that HEAD reaches. The words are here
only as checksums, and a hit is reported by its place, not by the word. A picture cannot be searched: look at a new or
changed one yourself, then add its line to ops/pictures.txt.
"""
import hashlib, re, subprocess, sys
from pathlib import Path

PARTS = {6: {"e1c426838ff61a28"}, 8: {"a3336ec1a7202879"}, 13: {"1e3d100203f408e2"}}   # length: checksums; found inside longer words too, in any case
WORDS = {"94b066e018349ccf"}                    # whole words, as written
ALLOWED = b"for banned in "                     # the unit test in src/main.rs that forbids such words in prompts
PICTURE = (".png", ".gif", ".jpg", ".jpeg", ".webp", ".ico", ".bmp", ".pdf", ".mp4", ".webm")
LIST = "ops/pictures.txt"


def sum16(word):
    return hashlib.sha256(b"nib:" + word).hexdigest()[:16]


def private(word, known={}):
    if word not in known:
        low = word.lower()
        known[word] = sum16(word) in WORDS or any(
            sum16(low[i:i + n]) in sums for n, sums in PARTS.items() for i in range(len(low) - n + 1))
    return known[word]


def hit(line):
    return ALLOWED not in line and any(private(w) for w in re.findall(rb"[A-Za-z0-9]+", line))


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True).stdout


def main():
    bad = []
    looked = {l.split()[0] for l in Path(LIST).read_text().splitlines() if l and l[0] != "#"} if Path(LIST).exists() else set()
    for name in filter(None, git("ls-files", "-z").split(b"\0")):
        path = Path(name.decode())
        if hit(name.replace(b"_", b" ")):
            bad.append("the name of a file in %s" % path.parent)
        if path.is_symlink() or not path.is_file():
            continue
        data = path.read_bytes()
        if path.suffix.lower() in PICTURE:
            if hashlib.sha256(data).hexdigest() not in looked:
                bad.append("%s: nobody has looked at this picture. Is a private word or name in it? If not, add to %s:\n    %s  %s"
                           % (path, LIST, hashlib.sha256(data).hexdigest(), path))
        elif b"\0" not in data[:8000]:
            bad += ["%s:%d" % (path, i) for i, line in enumerate(data.split(b"\n"), 1) if hit(line)]
    if git("rev-parse", "--is-shallow-repository").strip() == b"true":
        print("only a part of the history is here, commits are not checked")
    else:
        commit = b""
        for line in git("log", "-p", "--diff-merges=first-parent", "--no-color", "--no-ext-diff",
                        "--format=commit %H%n%an %ae %cn %ce%n%B", "HEAD").split(b"\n"):
            if re.fullmatch(rb"commit [0-9a-f]{40}", line):
                commit = line[7:15]
            elif hit(line):
                bad.append("commit " + commit.decode())
    for b in dict.fromkeys(bad):
        print(b)
    print("%d places with a private word or an unseen picture" % len(set(bad)) if bad else "no private words")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
