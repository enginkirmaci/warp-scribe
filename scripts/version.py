#!/usr/bin/env python3
"""warp-scribe's version writer.

version.toml is the source of truth. Cargo manifests and Cargo.lock are
derived from it. Every commit bumps PATCH through the pre-commit hook.

Commands:
  show [--json] [--next]
  bump {patch|minor|major} [--no-stage]
  sync
  check
  pre-commit [--dry-run]
  install-hooks
"""

from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import sys
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
VERSION_TOML = ROOT / "version.toml"
LOCK = ROOT / "Cargo.lock"
# vendor/ holds third-party crates with their own versions; only this app's
# manifests and lockfile follow version.toml.
SKIP_DIRS = {".git", "target", "out", "dist", ".build", "vendor"}
SEMVER = re.compile(
    r"^(?P<major>\d+)\.(?P<minor>\d+)\.(?P<patch>\d+)"
    r"(?:-(?P<pre>[0-9A-Za-z.-]+))?$"
)


def fail(message: str) -> "NoReturn":
    raise SystemExit(f"version: {message}")


def git(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *args], cwd=ROOT, text=True, capture_output=True, check=check
    )


def in_git() -> bool:
    return git("rev-parse", "--git-dir", check=False).returncode == 0


def read_version() -> str:
    if not VERSION_TOML.is_file():
        fail(f"{VERSION_TOML} is missing")
    import tomllib

    data = tomllib.loads(VERSION_TOML.read_text(encoding="utf-8"))
    version = str(data.get("version", "")).strip()
    if not SEMVER.match(version):
        fail(f"version.toml version {version!r} is not MAJOR.MINOR.PATCH")
    return version


@contextmanager
def version_lock():
    fh = open(VERSION_TOML, "r+", encoding="utf-8")
    try:
        try:
            import fcntl

            fcntl.flock(fh.fileno(), fcntl.LOCK_EX)
            unlock = lambda: fcntl.flock(fh.fileno(), fcntl.LOCK_UN)  # noqa: E731
        except ImportError:
            import msvcrt

            fh.seek(0)
            msvcrt.locking(fh.fileno(), msvcrt.LK_LOCK, 1)

            def unlock():
                fh.seek(0)
                msvcrt.locking(fh.fileno(), msvcrt.LK_UNLCK, 1)

        try:
            yield fh
        finally:
            unlock()
    finally:
        fh.close()


def write_version_file(version: str) -> None:
    text = VERSION_TOML.read_text(encoding="utf-8")
    new, count = re.subn(
        r'(?m)^(\s*version\s*=\s*")[^"]*(")',
        rf"\g<1>{version}\2",
        text,
        count=1,
    )
    if count != 1:
        fail("version.toml has no version line")
    with version_lock() as fh:
        fh.seek(0)
        fh.truncate()
        fh.write(new)
        fh.flush()
        os.fsync(fh.fileno())


def bump_semver(version: str, kind: str) -> str:
    match = SEMVER.match(version)
    assert match is not None
    if match.group("pre"):
        fail(f"cannot bump {version}: drop the pre-release suffix first")
    major, minor, patch = (int(match.group(k)) for k in ("major", "minor", "patch"))
    if kind == "patch":
        patch += 1
    elif kind == "minor":
        minor += 1
    elif kind == "major":
        major += 1
    else:
        fail(f"unknown bump kind {kind!r}")
    return f"{major}.{minor}.{patch}"


def manifests() -> list[Path]:
    return sorted(
        path
        for path in ROOT.rglob("Cargo.toml")
        if SKIP_DIRS.isdisjoint(path.relative_to(ROOT).parts)
    )


def rewrite_manifest(path: Path, version: str) -> bool:
    lines = path.read_text(encoding="utf-8").splitlines(keepends=True)
    in_package = False
    for index, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            in_package = stripped == "[package]"
            continue
        if in_package and re.match(r"^version\s*=", stripped):
            if re.search(r"version\.workspace\s*=\s*true", stripped):
                fail(f"{path.relative_to(ROOT)} inherits version.workspace; use a literal version")
            replacement = re.sub(r'"[^"]*"', f'"{version}"', line, count=1)
            if replacement == line:
                return False
            lines[index] = replacement
            path.write_text("".join(lines), encoding="utf-8")
            return True
    fail(f"{path.relative_to(ROOT)} has no [package] version line")


def find_cargo() -> str:
    cargo = shutil.which("cargo")
    if cargo:
        return cargo
    fallback = Path.home() / ".cargo" / "bin" / ("cargo.exe" if os.name == "nt" else "cargo")
    if fallback.is_file():
        return str(fallback)
    fail("cargo is not on PATH; a version change must refresh Cargo.lock")


def refresh_lock() -> None:
    cargo = find_cargo()
    for extra in (["--offline"], []):
        run = subprocess.run(
            [cargo, "update", "--workspace", *extra],
            cwd=ROOT,
            text=True,
            capture_output=True,
        )
        if run.returncode == 0:
            return
    fail(f"cargo update --workspace failed:\n{run.stderr.strip()}")


def sync_cargo(version: str) -> None:
    for path in manifests():
        rewrite_manifest(path, version)
    refresh_lock()


def check_locked() -> None:
    cargo = find_cargo()
    run = subprocess.run(
        [cargo, "metadata", "--locked", "--no-deps", "--format-version", "1"],
        cwd=ROOT,
        text=True,
        capture_output=True,
    )
    if run.returncode != 0:
        fail(f"Cargo.lock is stale; run `cargo update --workspace`:\n{run.stderr.strip()}")


def git_facts(version: str) -> dict:
    if not in_git():
        return {"commit": "unknown", "channel": "dev", "released": ""}
    head = git("rev-parse", "--short=7", "HEAD").stdout.strip()
    dirty = any(
        line and not line.endswith(" version.toml")
        for line in git("status", "--porcelain", "--untracked-files=normal").stdout.splitlines()
    )
    if dirty:
        head = f"{head}-dirty"
    tags = git("tag", "--points-at", "HEAD", "--list", "v*").stdout.split()
    tagged = f"v{version}" in tags or os.environ.get("GITHUB_REF") == f"refs/tags/v{version}"
    if tagged:
        match = SEMVER.match(version)
        pre = match.group("pre") if match else None
        if pre:
            channel = next((name for name in ("alpha", "beta", "rc") if name in pre), "pre")
        else:
            channel = "stable"
        released = git("log", "-1", "--format=%cs", "HEAD").stdout.strip()
    else:
        channel = "dev"
        released = ""
    return {"commit": head, "channel": channel, "released": released}


def facts() -> dict:
    version = read_version()
    return {"version": version, **git_facts(version)}


def stage(paths: list[Path]) -> None:
    if not in_git():
        return
    names = [str(path.relative_to(ROOT)) for path in paths]
    git("add", "--", *names, check=False)


def check_errors() -> list[str]:
    version = read_version()
    errors: list[str] = []
    for path in manifests():
        text = path.read_text(encoding="utf-8")
        if re.search(r"(?m)^\s*version\.workspace\s*=\s*true", text):
            errors.append(f"{path.relative_to(ROOT)}: version.workspace inherited; use a literal version")
        match = re.search(
            r'(?ms)^\[package\].*?^\s*version\s*=\s*"([^"]*)"',
            text,
        )
        if not match:
            errors.append(f"{path.relative_to(ROOT)}: no [package] version")
        elif match.group(1) != version:
            errors.append(
                f"{path.relative_to(ROOT)}: version is {match.group(1)}, version.toml is {version}"
            )
    app_file = ROOT / "app.toml"
    if app_file.is_file():
        import tomllib

        app = tomllib.loads(app_file.read_text(encoding="utf-8")).get("app", {})
        names = set()
        for path in manifests():
            match = re.search(r'(?m)^name\s*=\s*"([^"]*)"', path.read_text(encoding="utf-8"))
            if match:
                names.add(match.group(1))
        package = app.get("package")
        if package and package not in names:
            errors.append(f"app.toml package {package!r} is not a cargo package")
    check_locked()
    return errors


def cmd_show(argv: list[str]) -> int:
    data = facts()
    if "--next" in argv:
        print(bump_semver(data["version"], "patch"))
        return 0
    if "--json" in argv:
        print(json.dumps(data, sort_keys=True))
        return 0
    released = f" · released {data['released']}" if data["released"] else ""
    print(f"{data['version']} · {data['channel']} · {data['commit']}{released}")
    return 0


def cmd_bump(argv: list[str]) -> int:
    if not argv or argv[0] not in {"patch", "minor", "major"}:
        fail("usage: version.py bump {patch|minor|major}")
    kind = argv[0]
    old = read_version()
    new = bump_semver(old, kind)
    write_version_file(new)
    sync_cargo(new)
    if "--no-stage" not in argv:
        stage([VERSION_TOML, LOCK, *manifests()])
    print(f"version: {old} -> {new}")
    return 0


def cmd_sync(argv: list[str]) -> int:
    if argv:
        fail("usage: version.py sync")
    version = read_version()
    sync_cargo(version)
    print(f"version: {version}")
    return 0


def cmd_check(argv: list[str]) -> int:
    errors = check_errors()
    if errors:
        for error in errors:
            print(f"version: {error}", file=sys.stderr)
        return 1
    print(f"version: {read_version()} is consistent")
    return 0


def cmd_pre_commit(argv: list[str]) -> int:
    if os.environ.get("WARP_VERSION_SKIP") == "1":
        print("version: skipped (WARP_VERSION_SKIP=1)")
        return 0
    old = read_version()
    new = bump_semver(old, "patch")
    if "--dry-run" in argv:
        print(f"version: {old} -> {new}; would stage version.toml, Cargo.toml files, Cargo.lock")
        return 0
    write_version_file(new)
    sync_cargo(new)
    stage([VERSION_TOML, LOCK, *manifests()])
    print(f"version: {old} -> {new}")
    return 0


def cmd_install_hooks(argv: list[str]) -> int:
    if argv:
        fail("usage: version.py install-hooks")
    if not in_git():
        fail("not a git checkout")
    hook = ROOT / ".githooks" / "pre-commit"
    if not hook.is_file():
        fail(".githooks/pre-commit is missing")
    hook.chmod(0o755)
    git("config", "core.hooksPath", ".githooks")
    print("version: core.hooksPath -> .githooks")
    return 0


COMMANDS = {
    "show": cmd_show,
    "bump": cmd_bump,
    "sync": cmd_sync,
    "check": cmd_check,
    "pre-commit": cmd_pre_commit,
    "install-hooks": cmd_install_hooks,
}


def main(argv: list[str]) -> int:
    if not argv or argv[0] not in COMMANDS:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    return COMMANDS[argv[0]](argv[1:])


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
