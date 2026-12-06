#!/usr/bin/env python3
"""Statically verify a built HotPE Windows x64 portable package."""

import argparse
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import re
import struct
import subprocess
import xml.etree.ElementTree as ET

ROOT = "HotPE_Client"
PROGRAM = f"{ROOT}.exe"
DOCS_PROGRAM = "HotPE_Docs.exe"
DOCS_TOOLS = "resources/tools/docs"
DOCS_PROGRAM_PATH = f"{DOCS_TOOLS}/{DOCS_PROGRAM}"
WEBVIEW2_LOADER_PATH = f"{DOCS_TOOLS}/WebView2Loader.dll"
BROWSER_DLLS = ("chrome", "chromium", "electron", "webview2", "libcef", "msedge", "mshtml", "ieframe")
WINDOWS_DEVICE = re.compile(r"(?:CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|CLOCK\$|(?:COM|LPT)[1-9¹²³])", re.IGNORECASE)
PE_FORMAT = "<HHIIIHH"
ARCHIVE_MAGIC = b"7z\xbc\xaf'\x1c"
NOTICE_SOURCES = {
    "LICENSE": "LICENSE",
    "licenses/Semi-Icons.txt": "rust/ui/SEMI-ICONS-LICENSE.txt",
    "licenses/IconPark.txt": "rust/ui/ICON-PARK-LICENSE.txt",
    "licenses/HotPE-Docs-MIT.txt": "rust/help/LICENSE-MIT",
    "licenses/MiniSearch-MIT.txt": "rust/help/LICENSE-MINISEARCH",
    "licenses/Noto-Emoji-OFL.txt": "rust/ui/fonts/Noto-Emoji-OFL.txt",
}


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def digest_file(path: Path) -> str:
    with path.open("rb") as source:
        digest = sha256()
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
        return digest.hexdigest()


class PeImage:
    def __init__(self, image: bytes) -> None:
        self.image = image
        require(image[:2] == b"MZ", "executable lacks DOS signature")
        pe = struct.unpack_from("<I", image, 0x3C)[0]
        require(image[pe:pe + 4] == b"PE\0\0", "executable lacks PE signature")
        cpu, nsections, _, _, _, optional_size, flags = struct.unpack_from(PE_FORMAT, image, pe + 4)
        self.optional = pe + 24
        magic = struct.unpack_from("<H", image, self.optional)[0]
        require(cpu == 0x8664 and magic == 0x20B, "expected a Windows AMD64 PE32+ image")
        require(flags & 2 and not flags & 0x2000, "PE is not an executable")
        require(optional_size >= 112, "PE optional header is truncated")
        require(struct.unpack_from("<H", image, self.optional + 68)[0] == 2, "expected Windows GUI subsystem")
        self.image_base = struct.unpack_from("<Q", image, self.optional + 24)[0]
        self.directory_count = struct.unpack_from("<I", image, self.optional + 108)[0]
        require(self.directory_count <= (optional_size - 112) // 8, "PE directory table is truncated")
        self.sections = []
        for index in range(nsections):
            offset = self.optional + optional_size + index * 40 + 12
            address, size, file_offset = struct.unpack_from("<III", image, offset)
            self.sections.append((address, size, file_offset))

    def directory(self, index: int) -> tuple[int, int]:
        if index >= self.directory_count:
            return (0, 0)
        return struct.unpack_from("<II", self.image, self.optional + 112 + index * 8)

    def at(self, rva: int, length: int) -> tuple[int, int]:
        for address, raw_size, file_offset in self.sections:
            delta = rva - address
            if 0 <= delta < raw_size and length <= raw_size - delta:
                start = file_offset + delta
                end = file_offset + raw_size
                require(start + length <= len(self.image) and end <= len(self.image), "PE section is truncated")
                return start, end
        raise ValueError(f"PE data at RVA 0x{rva:x} falls outside a file-backed section")

    def imported_dlls(self) -> dict[str, list[str]]:
        result = {}
        for label, index, width in [("ordinary", 1, 20), ("delay", 13, 32)]:
            rva, size = self.directory(index)
            names = []
            require(bool(rva) == bool(size), f"{label} import directory has an incomplete RVA/size pair")
            if rva:
                start, _ = self.at(rva, size)
                for descriptor in range(start, start + size - width + 1, width):
                    raw = self.image[descriptor:descriptor + width]
                    if not any(raw):
                        break
                    if label == "ordinary":
                        name = struct.unpack_from("<I", raw, 12)[0]
                    else:
                        attributes, name = struct.unpack_from("<II", raw)
                        if not attributes & 1:
                            name -= self.image_base
                    first, end = self.at(name, 1)
                    terminator = self.image.find(b"\0", first, min(first + 260, end))
                    require(terminator > first, f"invalid {label} import DLL name")
                    names.append(self.image[first:terminator].decode("ascii"))
                else:
                    raise ValueError(f"{label} import table has no terminating descriptor")
            result[label] = names
        return result

    def resources(self, kind: int) -> dict[int, list[bytes]]:
        rva, size = self.directory(2)
        require(rva and size, "PE resources are missing")
        base, _ = self.at(rva, size)

        def children(relative: int) -> dict[int, int]:
            require(relative + 16 <= size, "resource directory is truncated")
            named, indexed = struct.unpack_from("<HH", self.image, base + relative + 12)
            start = relative + 16
            require(start + 8 * (named + indexed) <= size, "resource entries are truncated")
            entries = {}
            for index in range(named, named + indexed):
                ident, link = struct.unpack_from("<II", self.image, base + start + index * 8)
                require(not ident & 0x80000000 and ident not in entries, "invalid numeric resource ID")
                entries[ident] = link
            return entries

        def branch(link: int) -> dict[int, int]:
            require(link & 0x80000000, "missing resource subdirectory")
            return children(link & 0x7FFFFFFF)

        type_ref = children(0).get(kind)
        result = {}
        if type_ref is None:
            return result
        for ident, language_ref in branch(type_ref).items():
            entries = []
            for link in branch(language_ref).values():
                require(not link & 0x80000000 and link + 16 <= size, "invalid leaf resource reference")
                address, count = struct.unpack_from("<II", self.image, base + link)
                start, _ = self.at(address, count)
                entries.append(self.image[start:start + count])
            result[ident] = entries
        return result

    def verify_manifest(self, *, level: str = "requireAdministrator", per_monitor_v2: bool = True) -> None:
        manifests = self.resources(24).get(1, [])
        require(bool(manifests), "executable is missing manifest resource #1")
        for manifest in manifests:
            encoding = "utf-16" if manifest.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8-sig"
            xml = ET.fromstring(manifest.decode(encoding).rstrip("\0"))
            elevation = [node.attrib for node in xml.iter() if node.tag.endswith("}requestedExecutionLevel")]
            dpi = [node.text for node in xml.iter() if node.tag.endswith("}dpiAwareness")]
            require(
                len(elevation) == 1
                and elevation[0].get("level") == level
                and elevation[0].get("uiAccess") == "false",
                "unexpected manifest elevation or UI access policy",
            )
            if per_monitor_v2:
                require(dpi == ["PerMonitorV2"], "manifest is missing PerMonitorV2")

    def verify_icon(self, logo: bytes) -> int:
        reserved, kind, count = struct.unpack_from("<HHH", logo)
        require(reserved == 0 and kind == 1 and count > 0, "repository logo is not an ICO")
        expected = []
        for index in range(count):
            length, start = struct.unpack_from("<II", logo, 6 + 16 * index + 8)
            require(length and start + length <= len(logo), "repository logo has an invalid image entry")
            expected.append(sha256(logo[start:start + length]).digest())
        groups = self.resources(14).get(1, [])
        image_resources = self.resources(3)
        require(bool(groups), "PE icon group #1 is missing")
        for group in groups:
            reserved, kind, count = struct.unpack_from("<HHH", group)
            require(reserved == 0 and kind == 1 and count == len(expected), "icon group does not match the project logo")
            actual = []
            for index in range(count):
                length, ident = struct.unpack_from("<IH", group, 6 + 14 * index + 8)
                images = image_resources.get(ident, [])
                require(bool(images) and all(len(image) == length for image in images), "icon group references an invalid resource")
                hashes = {sha256(image).digest() for image in images}
                require(len(hashes) == 1, "PE icon language resources disagree")
                actual.append(hashes.pop())
            require(Counter(actual) == Counter(expected), "embedded icon images differ from logo.ico")
        return len(expected)


def read_archive_listing(seven_zip: Path, archive: Path) -> dict[str, bool]:
    result = subprocess.run(
        [str(seven_zip), "l", "-slt", "-ba", "-sccUTF-8", "--", str(archive)],
        check=True, capture_output=True, encoding="utf-8",
    )
    entries = {}
    lower_paths = set()
    for record in result.stdout.strip().split("\n\n"):
        props = dict(line.split(" = ", 1) for line in record.splitlines() if " = " in line)
        if "Path" not in props:
            continue
        name = props["Path"].replace("\\", "/").rstrip("/")
        parts = name.split("/")
        require(parts[0] == ROOT and not any(
            part in ("", ".", "..")
            or part[-1] in (" ", ".")
            or WINDOWS_DEVICE.fullmatch(part.split(".", 1)[0].rstrip()) is not None
            or any(ord(char) < 32 or char in ':*?"<>|' for char in part)
            for part in parts
        ), f"unexpected archive path: {name!r}")
        require(name.casefold() not in lower_paths, f"duplicate case-insensitive archive path: {name!r}")
        lower_paths.add(name.casefold())
        attributes = props.get("Attributes", "").split()
        require(
            not any(key.casefold().endswith("link") or key == "Reparse Point" for key in props)
            and not any(attr.startswith("l") for attr in attributes[1:]),
            f"unexpected archive link: {name!r}",
        )
        entries[name] = props.get("Folder") == "+" or bool(attributes and "D" in attributes[0])
    require(entries.get(ROOT) is True, f"archive root {ROOT!r} is missing")
    return entries


def archived_digest(seven_zip: Path, archive: Path, name: str) -> str:
    # Read the exact listed member to stdout. The checker never extracts to a destination path.
    process = subprocess.Popen(
        [str(seven_zip), "x", "-so", "-sccUTF-8", "--", str(archive), name],
        stdout=subprocess.PIPE,
    )
    digest = sha256()
    assert process.stdout is not None
    try:
        with process.stdout as stream:
            for block in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(block)
        require(process.wait() == 0, f"cannot read archive member: {name}")
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
    return digest.hexdigest()


def verify_imports(program: str, image: PeImage) -> None:
    imported = image.imported_dlls()
    matches = [(mode, name) for mode, dlls in imported.items() for name in dlls
               if any(needle in name.casefold() for needle in BROWSER_DLLS)]
    require(not matches, f"browser DLL imports found in {program}: {matches}")
    for mode, names in imported.items():
        print(f"{program} {mode} DLL imports: {', '.join(names) if names else '(none)'}")


def verify_release(repo: Path, exe: Path, docs_exe: Path, archive: Path, seven_zip: Path) -> None:
    image = PeImage(exe.read_bytes())
    image.verify_manifest()
    icons = image.verify_icon((repo / "logo.ico").read_bytes())
    print(f"{PROGRAM} PE32+ AMD64 GUI, expected manifest and {icons} project icon images")
    verify_imports(PROGRAM, image)
    docs_image = PeImage(docs_exe.read_bytes())
    docs_image.verify_manifest(level="asInvoker", per_monitor_v2=False)
    print(f"{DOCS_PROGRAM} PE32+ AMD64 GUI and asInvoker manifest")
    verify_imports(DOCS_PROGRAM, docs_image)

    with archive.open("rb") as stream:
        require(stream.read(len(ARCHIVE_MAGIC)) == ARCHIVE_MAGIC, "archive is not a 7-Zip file")
    entries = read_archive_listing(seven_zip, archive)
    sources = {f"{ROOT}/{PROGRAM}": exe, f"{ROOT}/{DOCS_PROGRAM_PATH}": docs_exe}
    for relative, source in NOTICE_SOURCES.items():
        sources[f"{ROOT}/{relative}"] = repo / source
    tool_paths = subprocess.run(
        ["git", "-C", str(repo), "ls-files", "-z", "--", "resources/tools"],
        check=True, capture_output=True, encoding="utf-8",
    ).stdout.split("\0")
    tools = [path for path in tool_paths if path]
    require(bool(tools), "no bundled tools were found in Git")
    for tool in tools:
        sources[f"{ROOT}/{tool}"] = repo / tool
    expected = {name: digest_file(source) for name, source in sources.items()}
    sdk = json.loads((repo / "rust/webview2-loader.json").read_text(encoding="utf-8"))
    require(
        any(entry["destination"] == WEBVIEW2_LOADER_PATH for entry in sdk["files"]),
        "the pinned WebView2 loader must be adjacent to the Docs helper",
    )
    for entry in sdk["files"]:
        expected[f"{ROOT}/{entry['destination']}"] = entry["sha256"]
    readme = f"{ROOT}/README.md"
    regular = expected.keys() | {readme}
    allowed_dirs = {ROOT}
    for file in regular:
        parts = file.split("/")
        allowed_dirs.update("/".join(parts[:index]) for index in range(1, len(parts)))
    license_dir = f"{ROOT}/licenses/rust"
    for path, is_dir in entries.items():
        allow_license = (path == license_dir and is_dir) or path.startswith(license_dir + "/")
        accepted = path in (allowed_dirs if is_dir else regular) or allow_license
        require(accepted, f"unexpected archive member: {path}")
    for name in regular:
        require(entries.get(name) is False, f"missing expected archive file: {name}")
    subprocess.run(
        [str(seven_zip), "t", "-bd", "-sccUTF-8", "--", str(archive)],
        check=True, stdout=subprocess.DEVNULL,
    )
    for name, digest in expected.items():
        require(archived_digest(seven_zip, archive, name) == digest, f"archive file differs from source: {name}")
    print(f"Verified {len(expected)} archive members against input files")
    print(f"EXE     {expected[f'{ROOT}/{PROGRAM}']}  {exe}")
    print(f"DOCS    {expected[f'{ROOT}/{DOCS_PROGRAM_PATH}']}  {docs_exe}")
    print(f"ARCHIVE {digest_file(archive)}  {archive}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True, type=Path)
    parser.add_argument("--docs-exe", type=Path, help=f"default: {DOCS_PROGRAM} next to --exe")
    parser.add_argument("--archive", required=True, type=Path)
    parser.add_argument("--seven-zip", type=Path, help="default: the bundled Windows 7-Zip executable")
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[1])
    args = parser.parse_args()
    repo = args.repo.resolve()
    seven_zip = args.seven_zip or (repo / "resources/tools/7z/7z.exe")
    exe = args.exe.resolve()
    docs_exe = args.docs_exe or exe.with_name(DOCS_PROGRAM)
    try:
        verify_release(repo, exe, docs_exe.resolve(), args.archive.resolve(), seven_zip.resolve())
    except (OSError, ValueError, struct.error, ET.ParseError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"release check failed: {error}\n")


if __name__ == "__main__":
    main()
