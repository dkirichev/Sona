#!/usr/bin/env python3
"""Who wrote what Sona is made of, and under which license: one file for every package.

  collect.py                      write clients/desktop/src/licenses.json
  collect.py --check              fail if that file is not what would be written now, or if a
                                  dependency has no license text; changes nothing
  collect.py --text <linux|windows|android>   the same as plain text, for one package
  collect.py --check-apk <apk>    fail if the APK holds a library parts.toml does not name

The crates of the three shipped targets come from Cargo.lock, their texts from the crates
themselves; `parts.toml` has the rest: texts for crates that ship none, C and C++ inside the
crates, the page's libraries, what an Android or Windows package adds. The network is never
used: the crates' sources have to be here already (`cargo fetch`, or any build).

Where a crate offers a choice of licenses one is taken, in the order of PREFER, whose text the
crate has. A crate whose text cannot be told stops this script; name it in parts.toml.
"""
import json, os, re, subprocess, sys, tomllib, zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
SHELL = REPO / "clients/desktop/src-tauri"
OUT = REPO / "clients/desktop/src/licenses.json"
TARGETS = {
    "linux": "x86_64-unknown-linux-gnu",
    "windows": "x86_64-pc-windows-msvc",
    "android": "aarch64-linux-android",
}
PREFER = """MIT MIT-0 ISC 0BSD Zlib BSD-2-Clause BSD-3-Clause Unlicense CC0-1.0 BSL-1.0 Unicode-3.0
IJG Apache-2.0 BlueOak-1.0.0 CDLA-Permissive-2.0 MPL-2.0""".split()
# What each text is known by.
KNOWN = {
    "MIT": r"Permission is hereby granted, free of charge, to any person obtaining",
    "Apache-2.0": r"Apache License\W+Version 2\.0, January 2004",
    "ISC": r"Permission to use, copy, modify, and(/or)? distribute this software for any purpose with or without fee is hereby granted, provided that the above",
    "Zlib": r"This software is provided .{1,8}as-is.{1,3}, without any express or implied warranty",
    "BSD-3-Clause": r"Redistribution and use in source and binary forms.*(Neither the names? of|The names? of .{0,80} may not be used)",
    "BSD-2-Clause": r"Redistribution and use in source and binary forms(?!.*(Neither the names? of|names? of .{0,80} may not be used))",
    "Unlicense": r"This is free and unencumbered software released into the public domain",
    "MPL-2.0": r"Mozilla Public License,? Version 2\.0",
    "Unicode-3.0": r"UNICODE LICENSE V3",
    "CDLA-Permissive-2.0": r"Community Data License Agreement - Permissive - Version 2\.0",
    "BSL-1.0": r"Boost Software License - Version 1\.0",
    "CC0-1.0": r"CC0 1\.0 Universal",
    "IJG": r"Independent JPEG Group",
}
TEXT_FILE = re.compile(r"^(un)?licen[cs]e|^copying|^copyright|^notice|[-_.]licen[cs]e(\.\w+)?$", re.I)


def die(*lines):
    sys.exit("error: " + "\n       ".join(lines))


def clean(text):
    """Line ends, trailing blanks and empty edges are nobody's license."""
    lines = [line.rstrip() for line in text.replace("\r\n", "\n").replace("\f", "").lstrip("\ufeff").split("\n")]
    return "\n".join(lines).strip("\n")


def kinds(text):
    flat = " ".join(re.sub(r"^[\s/*#>]+", "", line) for line in text.split("\n"))
    flat = re.sub(r"\s+", " ", flat)
    return {name for name, mark in KNOWN.items() if re.search(mark, flat, re.I)}


def choices(expression):
    """An SPDX expression as a list of alternatives, each a set of licenses."""
    words = re.findall(r"[()]|[^\s()]+", expression.replace("/", " OR "))
    at = 0

    def one():
        nonlocal at
        word = words[at]
        at += 1
        if word == "(":
            inner = either()
            at += 1
            return inner
        if words[at : at + 1] == ["WITH"]:
            at += 2
        return [{word}]

    def both():
        nonlocal at
        have = one()
        while words[at : at + 1] == ["AND"]:
            at += 1
            more = one()
            have = [a | b for a in have for b in more]
        return have

    def either():
        nonlocal at
        have = both()
        while words[at : at + 1] == ["OR"]:
            at += 1
            have = have + both()
        return have

    return either()


def rank(option):
    return max(PREFER.index(name) if name in PREFER else 99 for name in option), len(option)


def shipped_crates():
    """name, version -> (package, targets): what is compiled into the shell for each target.
    Not what only builds or tests it."""
    found = {}
    for system, target in TARGETS.items():
        run = subprocess.run(
            ["cargo", "metadata", "--offline", "--locked", "--format-version=1", "--filter-platform", target],
            cwd=SHELL, capture_output=True, text=True,
        )
        if run.returncode:
            die("cargo metadata failed; are the crates' sources here? (cargo fetch)", run.stderr.strip())
        meta = json.loads(run.stdout)
        packages = {p["id"]: p for p in meta["packages"]}
        nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
        seen, todo = set(), [meta["resolve"]["root"]]
        while todo:
            crate = todo.pop()
            if crate in seen:
                continue
            seen.add(crate)
            todo += [d["pkg"] for d in nodes[crate]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
        for crate in seen:
            p = packages[crate]
            if p["source"] is not None:  # Sona's own have no source: a path in this tree
                found.setdefault((p["name"], p["version"]), (p, set()))[1].add(system)
    return found


def text_of(path):
    return clean((HERE / "texts" / path).read_text(encoding="utf-8"))


def crate_texts(package, given):
    """The license taken, and its texts."""
    name, folder = package["name"], Path(package["manifest_path"]).parent
    if name in given:
        entry = given[name]
        return entry["license"], [text_of(t) for t in entry.get("texts", [])] + [
            clean((folder / f).read_text(encoding="utf-8")) for f in entry.get("files", [])
        ]
    files = {}
    names = {f.name for f in folder.iterdir() if f.is_file() and TEXT_FILE.search(f.name)}
    if package.get("license_file"):
        names.add(package["license_file"])
    for f in sorted(names):
        path = folder / f
        if path.is_file() and path.suffix not in (".rs", ".html", ".spdx"):
            text = clean(path.read_text(encoding="utf-8", errors="replace"))
            files[f] = (text, kinds(text))
    if not package["license"]:
        return None
    for option in sorted(choices(package["license"]), key=rank):
        taken = {f for f, (_, has) in files.items() if has & option}
        if option <= set().union(*(files[f][1] for f in taken)):
            # Of several files with the same license (a LICENSE beside a LICENSE-MIT), the
            # one that has only it.
            for f in sorted(taken, key=lambda f: -len(files[f][1])):
                rest = taken - {f}
                if rest and option <= set().union(*(files[r][1] for r in rest)) and files[f][1] - option:
                    taken = rest
            if "Apache-2.0" in option:
                taken |= {f for f in files if f.lower().startswith("notice")}
            return " AND ".join(sorted(option, key=PREFER.index)), [files[f][0] for f in sorted(taken)]
    return None


def spoken_for(name, license, texts):
    """What parts.toml says by hand has to be in the texts it names."""
    has = set().union(*(kinds(text) for text in texts)) if texts else set()
    said = set(re.findall(r"[\w.-]+", license)) & set(KNOWN)
    if said - has:
        die(f"parts.toml: {name} is under {license}, and its texts lack: {', '.join(sorted(said - has))}")


def collect():
    config = tomllib.loads((HERE / "parts.toml").read_text(encoding="utf-8"))
    given = {name: entry for entry in config["crate"] for name in entry["names"]}
    crates = shipped_crates()
    unused = set(given) - {name for name, _ in crates}
    if unused:
        die(f"parts.toml has texts for crates that are not in the build any more: {', '.join(sorted(unused))}")

    parts, missing = [], []
    for part in config["part"]:
        parts.append(
            {
                "name": part["name"],
                "version": part.get("version", ""),
                "license": part["license"],
                "url": part["url"],
                "in": part.get("in", list(TARGETS)),
                "texts": [clean((REPO / t).read_text(encoding="utf-8")) if "/" in t else text_of(t) for t in part["texts"]],
            }
        )
    for (name, version), (package, systems) in sorted(crates.items()):
        answer = crate_texts(package, given)
        if answer is None:
            missing.append(f"{name} {version} ({package['license']}): {Path(package['manifest_path']).parent}")
            continue
        if name in given:
            spoken_for(name, *answer)
        parts.append(
            {
                "name": name,
                "version": version,
                "license": answer[0],
                "url": f"https://crates.io/crates/{name}/{version}",
                "in": [s for s in TARGETS if s in systems],
                "texts": answer[1],
            }
        )
    if missing:
        die("no license text found for these; put one in packaging/licenses (parts.toml says how):", *missing)
    for part in parts:
        if part["name"] in {p["name"] for p in config["part"]}:
            spoken_for(part["name"], part["license"], part["texts"])
        if not part["texts"] or not all(part["texts"]):
            die(f"{part['name']}: no text")
    return parts


def as_json(parts):
    """Each text once (compared without its line breaks), one line per part and per text."""
    numbers, texts, rows = {}, [], []
    for part in parts:
        mine = []
        for text in part["texts"]:
            key = re.sub(r"\s+", " ", text)
            if key not in numbers:
                numbers[key] = len(texts)
                texts.append(text)
            if numbers[key] not in mine:
                mine.append(numbers[key])
        rows.append({**part, "texts": mine})
    line = lambda value: json.dumps(value, ensure_ascii=False)
    return (
        '{"parts": [\n' + ",\n".join(map(line, rows)) + '\n],\n"texts": [\n' + ",\n".join(map(line, texts)) + "\n]}\n"
    )


def as_text(system):
    """From the file, not from the crates: what a package says is what the app in it says."""
    data = json.loads(OUT.read_text(encoding="utf-8"))
    parts = [p for p in data["parts"] if system in p["in"]]
    used = sorted({t for p in parts for t in p["texts"]})
    number = {t: i + 1 for i, t in enumerate(used)}
    lines = ["Sona is made of the parts below. The numbers are those of the license texts that follow the list.", ""]
    for p in parts:
        refs = ", ".join(str(number[t]) for t in p["texts"])
        lines.append(f"{p['name']} {p['version']}".strip() + f": {p['license']} [{refs}]\n    {p['url']}")
    for t in used:
        lines += ["", "=" * 78, f"[{number[t]}]", "", data["texts"][t]]
    return "\n".join(lines) + "\n"


def check_apk(apk):
    """Libraries leave a mark in the APK: META-INF/<group>_<name>.version, <name>.properties."""
    config = tomllib.loads((HERE / "parts.toml").read_text(encoding="utf-8"))
    marks = [m for part in config["part"] for m in part.get("apk", [])]
    known = re.compile("|".join(f"(?:{m})" for m in marks))
    names = zipfile.ZipFile(apk).namelist()
    libraries = [
        n for n in names
        if re.fullmatch(r"META-INF/[^/]+\.version|[^/]+\.properties|META-INF/.*(LICEN[CS]E|NOTICE)[^/]*|lib/.*\.so", n)
    ]
    strange = [n for n in libraries if not known.fullmatch(n.removeprefix("META-INF/"))]
    if strange:
        die("the APK holds libraries packaging/licenses/parts.toml does not name:", *strange)
    print(f"ok: {len(libraries)} marks of libraries in the APK, all named")


def main():
    args = sys.argv[1:]
    if args[:1] == ["--text"] and len(args) == 2 and args[1] in TARGETS:
        sys.stdout.write(as_text(args[1]))
    elif args[:1] == ["--check-apk"] and len(args) == 2:
        check_apk(args[1])
    elif args in ([], ["--check"]):
        new = as_json(collect())
        old = OUT.read_text(encoding="utf-8") if OUT.exists() else ""
        if args:
            if new != old:
                before, after = (set(s.split("\n")) for s in (old, new))
                changed = [re.sub(r'^\{"name": "([^"]*)", "version": "([^"]*)".*', r"\1 \2", l)
                           for l in sorted(before ^ after) if l.startswith('{"name"')]
                die(f"{OUT.relative_to(REPO)} is not up to date: run packaging/licenses/collect.py and commit it",
                    *dict.fromkeys(changed[:12]))
            print("ok: every part of the packages has its license, and the list is up to date")
        else:
            OUT.write_text(new, encoding="utf-8")
            data = json.loads(new)
            print(f"{OUT.relative_to(REPO)}: {len(data['parts'])} parts, {len(data['texts'])} texts, {len(new.encode())} bytes")
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
