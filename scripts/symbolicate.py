#!/usr/bin/env python3
"""Offline symbolicator for Tabula Format 2 crash reports.

Resolves ASLR-independent `tabula+0x<offset>` frames against separated release
symbols (`.debug`, `.dSYM`, or `.pdb`) using `llvm-symbolizer`. Zero external
Python dependencies.
"""

from __future__ import annotations

import argparse
import contextlib
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from dataclasses import dataclass, field
from pathlib import Path

FRAME_RE = re.compile(
    r"^\s*#(?P<index>\d+)\s+(?P<module>\S+)\+0x(?P<offset>[0-9a-fA-F]+)(?:\s+\[(?P<trust>[^\]]+)\])?(?:\s+(?P<symbol>.+))?$"
)
MODULE_RE = re.compile(
    r"^\s*(?P<name>\S+)\s+debug-id=(?P<debug_id>\S+)\s+code-id=(?P<code_id>\S+)\s*$"
)
HEADER_RE = re.compile(r"^(?P<key>[A-Za-z][A-Za-z0-9 _-]*):\s*(?P<value>.*)$")
TARGET_TO_ARTIFACT = {
    "aarch64-apple-darwin": "macos-arm64",
    "x86_64-apple-darwin": "macos-x64",
    "x86_64-pc-windows-msvc": "windows-x64",
    "aarch64-pc-windows-msvc": "windows-arm64",
    "x86_64-unknown-linux-gnu": "linux-x64",
    "aarch64-unknown-linux-gnu": "linux-arm64",
}


@dataclass
class ModuleInfo:
    name: str
    debug_id: str
    code_id: str


@dataclass
class FrameInfo:
    index: int
    module: str
    offset: int
    trust: str = ""
    symbol: str = ""


@dataclass
class CrashReport:
    headers: dict[str, str] = field(default_factory=dict)
    modules: list[ModuleInfo] = field(default_factory=list)
    frames: list[FrameInfo] = field(default_factory=list)

    @property
    def version(self) -> str:
        raw = self.headers.get("Version", "").strip()
        return raw.split()[0] if raw else ""

    @property
    def target(self) -> str:
        return self.headers.get("Target", "").strip()

    def tabula_module(self) -> ModuleInfo | None:
        for mod in self.modules:
            if mod.name.lower() in {"tabula", "tabula.exe"}:
                return mod
        return None


def parse_report(text: str) -> CrashReport:
    report = CrashReport()
    section = "headers"
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        if stripped == "Breadcrumbs:":
            section = "breadcrumbs"
            continue
        if stripped == "Modules:":
            section = "modules"
            continue
        if stripped == "Backtrace:":
            section = "backtrace"
            continue
        if section == "headers":
            m = HEADER_RE.match(line)
            if m:
                report.headers[m.group("key").strip()] = m.group("value").strip()
        elif section == "modules":
            m = MODULE_RE.match(line)
            if m:
                report.modules.append(
                    ModuleInfo(
                        name=m.group("name"),
                        debug_id=m.group("debug_id"),
                        code_id=m.group("code_id"),
                    )
                )
        elif section == "backtrace":
            m = FRAME_RE.match(line)
            if m:
                report.frames.append(
                    FrameInfo(
                        index=int(m.group("index")),
                        module=m.group("module"),
                        offset=int(m.group("offset"), 16),
                        trust=m.group("trust") or "",
                        symbol=m.group("symbol") or "",
                    )
                )
    return report


def lookup_offset(frame: FrameInfo) -> int:
    """Return the call-site instruction offset recorded in Format 2 reports.

    Both `minidump-unwind` (architecture-specific caller adjustment: -1 on x86/x86_64,
    -4 on arm64) and Tabula's fallback panic walker already emit call-site offsets,
    so no second subtraction is applied here.
    """
    return frame.offset


def find_llvm_symbolizer() -> str:
    env_path = os.environ.get("LLVM_SYMBOLIZER")
    if env_path and shutil.which(env_path):
        return env_path
    if env_path and Path(env_path).is_file():
        return env_path
    try:
        sysroot = subprocess.check_output(
            ["rustc", "--print", "sysroot"], text=True, stderr=subprocess.DEVNULL
        ).strip()
        rustlib = Path(sysroot) / "lib" / "rustlib"
        if rustlib.is_dir():
            for name in ("llvm-symbolizer", "llvm-symbolizer.exe"):
                matches = sorted(rustlib.glob(f"*/bin/{name}"))
                if matches:
                    return str(matches[0])
    except (OSError, subprocess.SubprocessError):
        pass
    found = shutil.which("llvm-symbolizer")
    if found:
        return found
    raise RuntimeError(
        "llvm-symbolizer not found. Install it with `rustup component add llvm-tools` "
        "or set LLVM_SYMBOLIZER=/path/to/llvm-symbolizer."
    )


def normalize_id(raw: str) -> str:
    return re.sub(r"[^0-9a-fA-F]", "", raw).lower()


def extract_symbol_archive(archive: Path, dest: Path) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    dest_resolved = dest.resolve()
    name = archive.name.lower()
    if name.endswith(".tar.gz") or name.endswith(".tgz"):
        with tarfile.open(archive, "r:gz") as tf:
            for member in tf.getmembers():
                if (
                    member.issym()
                    or member.islnk()
                    or not (member.isfile() or member.isdir())
                ):
                    raise RuntimeError(f"Refusing non-regular entry in archive: {member.name}")
                target = (dest_resolved / member.name).resolve()
                if not target.is_relative_to(dest_resolved):
                    raise RuntimeError(f"Refusing unsafe path in archive: {member.name}")
            if hasattr(tarfile, "data_filter"):
                tf.extractall(dest, filter="data")
            else:
                tf.extractall(dest)
    elif name.endswith(".zip"):
        with zipfile.ZipFile(archive, "r") as zf:
            for info in zf.infolist():
                if ((info.external_attr >> 16) & 0o170000) == 0o120000:
                    raise RuntimeError(f"Refusing symlink in archive: {info.filename}")
                target = (dest_resolved / info.filename).resolve()
                if not target.is_relative_to(dest_resolved):
                    raise RuntimeError(f"Refusing unsafe path in archive: {info.filename}")
            zf.extractall(dest)
    else:
        raise RuntimeError(f"Unsupported symbol archive format: {archive}")


def locate_symbol_file(
    symbols_path: Path, stack: contextlib.ExitStack | None = None
) -> Path:
    if symbols_path.is_file():
        name = symbols_path.name.lower()
        if name.endswith((".tar.gz", ".tgz", ".zip")):
            if stack is None:
                raise RuntimeError("ExitStack is required when extracting a symbol archive")
            extract_dir = Path(
                stack.enter_context(tempfile.TemporaryDirectory(prefix="tabula-sym-"))
            )
            extract_symbol_archive(symbols_path, extract_dir)
            return locate_symbol_file(extract_dir, stack)
        return symbols_path
    if symbols_path.name.endswith(".dSYM") and symbols_path.is_dir():
        dwarf_dir = symbols_path / "Contents" / "Resources" / "DWARF"
        if dwarf_dir.is_dir():
            files = sorted(p for p in dwarf_dir.iterdir() if p.is_file())
            if files:
                return files[0]
    if symbols_path.is_dir():
        for dsym in sorted(symbols_path.rglob("*.dSYM")):
            if dsym.is_dir():
                return locate_symbol_file(dsym, stack)
        for pattern in ("*.pdb", "*.debug", "tabula", "tabula.exe"):
            matches = sorted(p for p in symbols_path.rglob(pattern) if p.is_file())
            if matches:
                return matches[0]
    raise RuntimeError(f"No symbol file (.dSYM, .pdb, or .debug) found in {symbols_path}")


def read_symbol_build_id(symbol_file: Path) -> str | None:
    """Best-effort extraction of build-id / UUID for mismatch detection."""
    readelf = shutil.which("readelf") or shutil.which("llvm-readelf")
    if readelf and symbol_file.suffix == ".debug":
        try:
            out = subprocess.check_output(
                [readelf, "-n", str(symbol_file)], text=True, stderr=subprocess.DEVNULL
            )
            m = re.search(r"Build ID:\s*([0-9a-fA-F]+)", out)
            if m:
                return m.group(1).lower()
        except (OSError, subprocess.SubprocessError):
            pass
    dwarfdump = shutil.which("dwarfdump")
    if dwarfdump and "Contents/Resources/DWARF" in symbol_file.as_posix():
        try:
            out = subprocess.check_output(
                [dwarfdump, "--uuid", str(symbol_file)], text=True, stderr=subprocess.DEVNULL
            )
            m = re.search(r"UUID:\s*([0-9a-fA-F-]+)", out)
            if m:
                return normalize_id(m.group(1))
        except (OSError, subprocess.SubprocessError):
            pass
    return None


def verify_module_id(module: ModuleInfo | None, symbol_file: Path, force: bool) -> None:
    if module is None:
        return
    expected_code = normalize_id(module.code_id) if module.code_id not in ("", "none") else ""
    expected_debug = (
        normalize_id(module.debug_id) if module.debug_id not in ("", "none") else ""
    )
    if not expected_code and not expected_debug:
        return
    if set(expected_debug) == {"0"} and not expected_code:
        return
    actual = read_symbol_build_id(symbol_file)
    if not actual:
        return
    matched = actual == expected_code or (
        expected_debug and expected_debug.startswith(actual)
    ) or (expected_code and actual.startswith(expected_code))
    if not matched:
        msg = (
            f"Symbol ID mismatch for {module.name}: report has "
            f"debug-id={module.debug_id} code-id={module.code_id}, "
            f"symbol file has {actual}"
        )
        if force:
            print(f"warning: {msg}", file=sys.stderr)
        else:
            raise RuntimeError(f"{msg} (pass --force to override)")


def download_release_symbols(version: str, target: str) -> Path:
    artifact = TARGET_TO_ARTIFACT.get(target)
    if not artifact:
        raise RuntimeError(f"Unsupported target triple in report: {target!r}")
    cache_dir = Path(".cache") / "symbols" / version / target
    if cache_dir.is_dir():
        try:
            return locate_symbol_file(cache_dir)
        except RuntimeError:
            pass
    if not shutil.which("gh"):
        raise RuntimeError(
            "GitHub CLI (`gh`) not found. Install `gh` or pass --symbols /path/to/symbols."
        )
    cache_dir.mkdir(parents=True, exist_ok=True)
    pattern = f"tabula-symbols-{version}-{artifact}.*"
    subprocess.run(
        ["gh", "release", "download", f"v{version}", "-p", pattern, "-D", str(cache_dir)],
        check=True,
    )
    for archive in sorted(cache_dir.iterdir()):
        if archive.is_file() and archive.name.lower().endswith((".tar.gz", ".tgz", ".zip")):
            extract_symbol_archive(archive, cache_dir)
    return locate_symbol_file(cache_dir)


def run_symbolizer(symbolizer: str, symbol_file: Path, offsets: list[int]) -> list[str]:
    if not offsets:
        return []
    payload = "".join(f"0x{off:x}\n" for off in offsets)
    proc = subprocess.run(
        [
            symbolizer,
            "--demangle",
            "--inlines",
            "--relative-address",
            f"--obj={symbol_file}",
        ],
        input=payload,
        text=True,
        capture_output=True,
        check=True,
    )
    blocks = proc.stdout.replace("\r\n", "\n").strip().split("\n\n")
    return blocks


def format_symbolicated(report: CrashReport, resolved_blocks: dict[int, str]) -> str:
    lines: list[str] = []
    for key in ("Kind", "Fingerprint", "Version", "Target", "Reason", "Location"):
        if key in report.headers:
            lines.append(f"{key}: {report.headers[key]}")
    lines.append("")
    lines.append("Backtrace:")
    for frame in report.frames:
        header = f"  #{frame.index:<2} {frame.module}+0x{frame.offset:08x}"
        if frame.trust:
            header += f"  [{frame.trust}]"
        resolved = resolved_blocks.get(frame.index)
        if resolved:
            lines.append(header)
            for subline in resolved.splitlines():
                lines.append(f"       {subline}")
        else:
            suffix = f"  {frame.symbol}" if frame.symbol else ""
            lines.append(header + suffix)
    return "\n".join(lines) + "\n"


def symbolicate(report_path: Path, symbols: Path | None, force: bool) -> str:
    text = report_path.read_text(encoding="utf-8")
    report = parse_report(text)
    if not report.frames:
        raise RuntimeError("No Backtrace frames found in crash report.")
    with contextlib.ExitStack() as stack:
        if symbols is not None:
            symbol_file = locate_symbol_file(symbols, stack)
        else:
            if not report.version or not report.target:
                raise RuntimeError(
                    "Report lacks Version or Target header; pass --symbols explicitly."
                )
            symbol_file = download_release_symbols(report.version, report.target)
        verify_module_id(report.tabula_module(), symbol_file, force)
        symbolizer = find_llvm_symbolizer()
        tabula_frames = [
            f for f in report.frames if f.module.lower() in {"tabula", "tabula.exe"}
        ]
        offsets = [lookup_offset(f) for f in tabula_frames]
        blocks = run_symbolizer(symbolizer, symbol_file, offsets)
        resolved = {
            frame.index: block for frame, block in zip(tabula_frames, blocks, strict=False)
        }
        return format_symbolicated(report, resolved)


class SymbolicateTests(unittest.TestCase):
    SAMPLE = """Tabula Crash Report
Format: 2
Kind: native
Fingerprint: a1b2c3d4
Version: 0.1.0 (8f2a91c3e)
Target: x86_64-unknown-linux-gnu
Build: release
Locale: en-US
Mode: gui
Time: 2026-12-25T05:18:29.123Z
Thread: main
Reason: SIGSEGV / SEGV_MAPERR
Location: unknown

Breadcrumbs:
  +0001.2s app:start

Modules:
  tabula  debug-id=7F4A2B1C9E8D4F30A1B2C3D4E5F607180  code-id=7f4a2b1c9e8d4f30a1b2c3d4e5f60718
  libodbc.so.2  debug-id=000000000000000000000000000000000  code-id=none

Backtrace:
  #0  libodbc.so.2+0x00018a40  [context]
  #1  tabula+0x0041c2a0  [fp]
  #2  tabula+0x001920e8  [cfi]
"""

    def test_parse_and_call_site_offsets_preserved(self) -> None:
        report = parse_report(self.SAMPLE)
        self.assertEqual(report.version, "0.1.0")
        self.assertEqual(report.target, "x86_64-unknown-linux-gnu")
        mod = report.tabula_module()
        self.assertIsNotNone(mod)
        assert mod is not None
        self.assertEqual(mod.code_id, "7f4a2b1c9e8d4f30a1b2c3d4e5f60718")
        self.assertEqual(len(report.frames), 3)
        self.assertEqual(lookup_offset(report.frames[0]), 0x00018A40)
        self.assertEqual(lookup_offset(report.frames[1]), 0x0041C2A0)

    def test_format_symbolicated(self) -> None:
        report = parse_report(self.SAMPLE)
        output = format_symbolicated(
            report, {1: "tabula::ui::run\ntabula/src/ui.rs:42:5"}
        )
        self.assertIn("Fingerprint: a1b2c3d4", output)
        self.assertIn("tabula::ui::run", output)
        self.assertIn("libodbc.so.2+0x00018a40", output)

    def test_archive_traversal_and_symlink_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            bad_zip = Path(tmp) / "bad.zip"
            with zipfile.ZipFile(bad_zip, "w") as zf:
                zf.writestr("../escape.debug", "boom")
            with self.assertRaises(RuntimeError):
                extract_symbol_archive(bad_zip, Path(tmp) / "out")

            sibling_zip = Path(tmp) / "sibling.zip"
            with zipfile.ZipFile(sibling_zip, "w") as zf:
                zf.writestr("../out-evil/escape.debug", "boom")
            with self.assertRaises(RuntimeError):
                extract_symbol_archive(sibling_zip, Path(tmp) / "out")

            symlink_tar = Path(tmp) / "symlink.tar.gz"
            with tarfile.open(symlink_tar, "w:gz") as tf:
                info = tarfile.TarInfo("link.debug")
                info.type = tarfile.SYMTYPE
                info.linkname = "/etc/passwd"
                tf.addfile(info)
            with self.assertRaises(RuntimeError):
                extract_symbol_archive(symlink_tar, Path(tmp) / "out")

    def test_archive_tempdir_cleaned_up_on_exit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            good_tar = Path(tmp) / "syms.tar.gz"
            payload = Path(tmp) / "tabula.debug"
            payload.write_bytes(b"ELF")
            with tarfile.open(good_tar, "w:gz") as tf:
                tf.add(payload, arcname="tabula.debug")
            with contextlib.ExitStack() as stack:
                extracted = locate_symbol_file(good_tar, stack)
                self.assertTrue(extracted.is_file())
                temp_parent = extracted.parent
            self.assertFalse(temp_parent.exists())

    def test_verify_module_id_mismatch_raises(self) -> None:
        mod = ModuleInfo("tabula", "deadbeef00000000", "deadbeef")
        with tempfile.TemporaryDirectory() as tmp:
            fake = Path(tmp) / "tabula.debug"
            fake.write_bytes(b"")
            orig = globals()["read_symbol_build_id"]
            globals()["read_symbol_build_id"] = lambda _: "cafebabe"
            try:
                with self.assertRaises(RuntimeError):
                    verify_module_id(mod, fake, force=False)
                verify_module_id(mod, fake, force=True)
            finally:
                globals()["read_symbol_build_id"] = orig


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, help="Path to a Tabula Format 2 crash report")
    parser.add_argument("--symbols", type=Path, help="Path to .dSYM, .pdb, .debug, archive, or dir")
    parser.add_argument("--force", action="store_true", help="Proceed despite build-id mismatch")
    parser.add_argument("--self-test", action="store_true", help="Run built-in unit tests")
    args = parser.parse_args(argv)
    if args.self_test:
        suite = unittest.defaultTestLoader.loadTestsFromTestCase(SymbolicateTests)
        result = unittest.TextTestRunner(verbosity=2).run(suite)
        return 0 if result.wasSuccessful() else 1
    if not args.report:
        parser.error("--report is required unless --self-test is given")
    try:
        sys.stdout.write(symbolicate(args.report, args.symbols, args.force))
        return 0
    except Exception as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
