"""SemVer 2.0.0 parsing, precedence comparison, Cargo sync, and CI release resolution."""
from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
CARGO_TOML = ROOT / "Cargo.toml"
MAX_VERSION_LEN = 128

_SEMVER_RE = re.compile(
    r"^(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)\.(?P<patch>0|[1-9]\d*)"
    r"(?:-(?P<pre>[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
    r"(?:\+(?P<build>[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$"
)
_BUMP_ORDER = {"skip": 0, "patch": 1, "minor": 2, "major": 3}


def _parse_pre_ident(part: str) -> int | str:
    if part.isdigit():
        if len(part) > 1 and part.startswith("0"):
            raise ValueError(f"prerelease numeric identifier cannot have leading zero: {part!r}")
        return int(part)
    return part


@dataclass(frozen=True)
class SemVer:
    major: int
    minor: int
    patch: int
    pre: tuple[int | str, ...] = ()
    build: tuple[str, ...] = ()

    @classmethod
    def parse(cls, raw: str) -> "SemVer":
        if not raw or len(raw) > MAX_VERSION_LEN:
            raise ValueError(f"invalid SemVer length: {raw!r}")
        m = _SEMVER_RE.fullmatch(raw)
        if not m:
            raise ValueError(f"invalid SemVer 2.0.0 version: {raw!r}")
        pre_raw = m.group("pre")
        build_raw = m.group("build")
        pre = tuple(_parse_pre_ident(p) for p in pre_raw.split(".")) if pre_raw else ()
        build = tuple(build_raw.split(".")) if build_raw else ()
        return cls(
            major=int(m.group("major")),
            minor=int(m.group("minor")),
            patch=int(m.group("patch")),
            pre=pre,
            build=build,
        )

    def __str__(self) -> str:
        core = f"{self.major}.{self.minor}.{self.patch}"
        if self.pre:
            core += "-" + ".".join(str(p) for p in self.pre)
        if self.build:
            core += "+" + ".".join(self.build)
        return core

    @property
    def is_prerelease(self) -> bool:
        return bool(self.pre)

    @property
    def tag_name(self) -> str:
        core = f"v{self.major}.{self.minor}.{self.patch}"
        if self.pre:
            core += "-" + ".".join(str(p) for p in self.pre)
        return core

    @property
    def artifact_version(self) -> str:
        return str(self).replace("+", ".")

    @property
    def build_number(self) -> int:
        if self.build and self.build[0].isdigit():
            return int(self.build[0])
        return 0

    @property
    def numeric_version(self) -> str:
        for name, val in (
            ("major", self.major),
            ("minor", self.minor),
            ("patch", self.patch),
            ("build", self.build_number),
        ):
            if not (0 <= val <= 65535):
                raise ValueError(f"Windows PE version {name}={val} exceeds u16 range (0..65535)")
        return f"{self.major}.{self.minor}.{self.patch}.{self.build_number}"

    def cmp_precedence(self, other: "SemVer") -> int:
        a = (self.major, self.minor, self.patch)
        b = (other.major, other.minor, other.patch)
        if a != b:
            return -1 if a < b else 1
        if not self.pre and not other.pre:
            return 0
        if not self.pre:
            return 1
        if not other.pre:
            return -1
        for x, y in zip(self.pre, other.pre):
            if x == y:
                continue
            if isinstance(x, int) and isinstance(y, int):
                return -1 if x < y else 1
            if isinstance(x, int):
                return -1
            if isinstance(y, int):
                return 1
            return -1 if x < y else 1
        if len(self.pre) == len(other.pre):
            return 0
        return -1 if len(self.pre) < len(other.pre) else 1

    def with_build(self, build: int | tuple[str, ...]) -> "SemVer":
        if isinstance(build, int):
            if build < 0:
                raise ValueError(f"build number must be >= 0, got {build}")
            b = (str(build),)
        else:
            b = build
        return SemVer(self.major, self.minor, self.patch, self.pre, b)

    def bump(self, kind: str, build: int, prerelease: str = "") -> "SemVer":
        if kind not in ("major", "minor", "patch"):
            raise ValueError(f"unsupported bump kind: {kind!r}")

        pre_label = prerelease.strip().lstrip("-")
        if kind == "major":
            if self.pre and not pre_label and self.minor == 0 and self.patch == 0:
                major, minor, patch = self.major, 0, 0
            else:
                major, minor, patch = self.major + 1, 0, 0
        elif kind == "minor":
            if self.pre and not pre_label and self.patch == 0:
                major, minor, patch = self.major, self.minor, 0
            else:
                major, minor, patch = self.major, self.minor + 1, 0
        else:
            if self.pre and not pre_label:
                major, minor, patch = self.major, self.minor, self.patch
            else:
                major, minor, patch = self.major, self.minor, self.patch + 1

        next_pre: tuple[int | str, ...] = ()
        if pre_label:
            parts = tuple(_parse_pre_ident(p) for p in pre_label.split("."))
            if (major, minor, patch) == (self.major, self.minor, self.patch) and self.pre:
                # Stepping an existing prerelease series (e.g. 0.2.0-rc.1 -> 0.2.0-rc.2).
                if len(self.pre) >= 2 and isinstance(self.pre[-1], int) and self.pre[: len(parts)] == parts:
                    next_pre = self.pre[:-1] + (self.pre[-1] + 1,)
                elif len(parts) == 1:
                    next_pre = parts + (1,)
                else:
                    next_pre = parts
            elif len(parts) == 1 and not isinstance(parts[0], int):
                next_pre = parts + (1,)
            else:
                next_pre = parts

        candidate = SemVer(major, minor, patch, next_pre, (str(build),))
        if candidate.cmp_precedence(self) <= 0:
            # Ensure prerelease target strictly advances if e.g. same core version requested.
            if next_pre and isinstance(next_pre[-1], int):
                candidate = SemVer(
                    major, minor, patch, next_pre[:-1] + (next_pre[-1] + 1,), (str(build),)
                )
            elif not next_pre:
                candidate = SemVer(major, minor, patch + 1, (), (str(build),))
            else:
                candidate = SemVer(major, minor, patch, next_pre + (1,), (str(build),))
        return candidate


def read_workspace_version(cargo_toml: Path = CARGO_TOML) -> SemVer:
    data = tomllib.loads(cargo_toml.read_text(encoding="utf-8"))
    raw = data["workspace"]["package"]["version"]
    return SemVer.parse(raw)


def set_workspace_version(version: SemVer, cargo_toml: Path = CARGO_TOML) -> None:
    text = cargo_toml.read_text(encoding="utf-8")
    newline = "\r\n" if "\r\n" in text else "\n"
    lines = text.splitlines()
    in_ws_pkg = False
    replaced = False
    for idx, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            in_ws_pkg = stripped == "[workspace.package]"
            continue
        if in_ws_pkg and re.match(r'^version\s*=\s*"[^"]*"', stripped):
            lines[idx] = f'version = "{version}"'
            replaced = True
            break
    if not replaced:
        raise RuntimeError(f"could not locate [workspace.package].version in {cargo_toml}")
    updated = newline.join(lines) + (newline if text.endswith(("\n", "\r")) else "")
    cargo_toml.write_text(updated, encoding="utf-8")
    parsed = read_workspace_version(cargo_toml)
    if parsed != version:
        raise RuntimeError(f"verification failed after updating {cargo_toml}: got {parsed}")


def _git(repo: Path, *args: str) -> str:
    return subprocess.check_output(
        ["git", "-C", str(repo), *args],
        text=True,
        encoding="utf-8",
        errors="replace",
    )


def find_latest_release_tag(repo: Path) -> tuple[str | None, SemVer | None, int]:
    out = _git(repo, "tag", "-l", "v*")
    tags: list[tuple[str, SemVer]] = []
    for raw in out.splitlines():
        name = raw.strip()
        if not name.startswith("v"):
            continue
        try:
            ver = SemVer.parse(name[1:])
        except ValueError:
            continue
        tags.append((name, ver))
    if not tags:
        return None, None, 0

    best_tag, best_ver = tags[0]
    for tag, ver in tags[1:]:
        if ver.cmp_precedence(best_ver) > 0:
            best_tag, best_ver = tag, ver

    subject = _git(
        repo, "for-each-ref", "--format=%(contents:subject)", f"refs/tags/{best_tag}"
    ).strip()
    last_build = best_ver.build_number
    m = re.search(r"QuietShift\s+([^\s]+)", subject)
    if m:
        try:
            annotated_ver = SemVer.parse(m.group(1))
            last_build = max(last_build, annotated_ver.build_number)
        except ValueError:
            pass
    return best_tag, best_ver, last_build


def read_commits_since(repo: Path, last_tag: str | None) -> list[str]:
    rev_range = f"{last_tag}..HEAD" if last_tag else "HEAD"
    try:
        out = _git(repo, "log", rev_range, "--format=%B%x1e")
    except subprocess.CalledProcessError:
        return []
    return [c.strip() for c in out.split("\x1e") if c.strip()]


def _classify_commit(msg: str) -> tuple[str | None, str]:
    """Return (explicit_directive_or_skip, conventional_level)."""
    lower = msg.lower()
    if "[skip release]" in lower or "[release skip]" in lower:
        return "skip", "patch"

    explicit: str | None = None
    for tag, lvl in (
        ("[major]", "major"),
        ("[bump:major]", "major"),
        ("[minor]", "minor"),
        ("[bump:minor]", "minor"),
        ("[patch]", "patch"),
        ("[bump:patch]", "patch"),
    ):
        if tag in lower:
            if explicit is None or _BUMP_ORDER[lvl] > _BUMP_ORDER[explicit]:
                explicit = lvl

    first_line = msg.splitlines()[0].strip() if msg.splitlines() else ""
    has_breaking_bang = bool(re.match(r"^[A-Za-z0-9_-]+(?:\([^)]+\))?!:", first_line))
    has_breaking_footer = bool(
        re.search(r"^BREAKING[ -]CHANGE\s*:", msg, flags=re.IGNORECASE | re.MULTILINE)
    )
    if has_breaking_bang or has_breaking_footer:
        return explicit, "major"
    if re.match(r"^feat(?:\([^)]+\))?:", first_line, flags=re.IGNORECASE):
        return explicit, "minor"
    return explicit, "patch"


def resolve_release(
    *,
    cargo_version: SemVer,
    last_tag: str | None,
    last_tag_version: SemVer | None,
    last_build: int,
    commits: list[str],
    pr_labels: list[str],
    dispatch_bump: str = "",
    dispatch_version: str = "",
    prerelease: str = "",
    build_number: int | None = None,
) -> dict[str, object]:
    if build_number is not None and build_number < 1:
        raise ValueError(f"build_number must be >= 1, got {build_number}")
    target_build = (
        build_number
        if build_number is not None
        else max(cargo_version.build_number, last_build) + 1
    )
    normalized_labels = {lbl.strip().lower() for lbl in pr_labels if lbl.strip()}

    def _result(
        should_release: bool,
        ver: SemVer,
        bump: str,
        reason: str,
    ) -> dict[str, object]:
        return {
            "should_release": should_release,
            "version": str(ver),
            "tag": ver.tag_name,
            "artifact_version": ver.artifact_version,
            "numeric_version": ver.numeric_version,
            "prerelease": ver.is_prerelease,
            "bump": bump,
            "reason": reason,
            "previous_version": str(last_tag_version) if last_tag_version else "",
            "previous_tag": last_tag or "",
            "build": ver.build_number,
        }

    # 1. Explicit workflow_dispatch version override
    if dispatch_version.strip():
        ver = SemVer.parse(dispatch_version.strip())
        if not ver.build:
            ver = ver.with_build(target_build)
        elif build_number is None and last_tag_version and ver.build_number < target_build:
            ver = ver.with_build(target_build)
        if last_tag_version and ver.cmp_precedence(last_tag_version) <= 0:
            raise ValueError(
                f"dispatch version {ver} must have strictly greater SemVer precedence than last tag {last_tag_version}"
            )
        return _result(True, ver, "manual", f"workflow_dispatch explicit version {ver}")

    # 2. Explicit workflow_dispatch bump
    if dispatch_bump.strip():
        bump = dispatch_bump.strip().lower()
        base = last_tag_version or cargo_version
        if last_tag_version is None and not prerelease.strip():
            ver = (
                cargo_version.with_build(target_build)
                if build_number is not None
                else cargo_version
            )
        else:
            ver = base.bump(bump, target_build, prerelease=prerelease)
        return _result(True, ver, bump, f"workflow_dispatch {bump} bump")

    # 3. Skip signal from PR label or HEAD commit (older skipped commits must not block newer changes)
    if "release:skip" in normalized_labels:
        base = last_tag_version or cargo_version
        return _result(False, base, "skip", "release skipped via release:skip label")

    if commits and _classify_commit(commits[0])[0] == "skip":
        base = last_tag_version or cargo_version
        return _result(
            False, base, "skip", "release skipped via HEAD commit [skip release]"
        )

    explicit_levels: list[str] = []
    conv_levels: list[str] = []
    for msg in commits:
        explicit, conv = _classify_commit(msg)
        if explicit == "skip":
            continue
        if explicit:
            explicit_levels.append(explicit)
        conv_levels.append(conv)

    # 4. Initial release (no prior tag)
    if last_tag_version is None:
        ver = (
            cargo_version.with_build(target_build)
            if build_number is not None
            else cargo_version
        )
        return _result(
            True,
            ver,
            "initial",
            f"initial release from Cargo.toml ({ver})",
        )

    # 5. Manual Cargo.toml bump higher than last tag
    if cargo_version.cmp_precedence(last_tag_version) > 0:
        if build_number is not None:
            ver = cargo_version.with_build(target_build)
        else:
            ver = cargo_version
            if ver.build_number < target_build:
                ver = ver.with_build(target_build)
        return _result(
            True,
            ver,
            "manual",
            f"manual Cargo.toml bump ({last_tag_version} -> {ver})",
        )

    # 6. PR labels & commit directives
    for lbl, lvl in (
        ("release:major", "major"),
        ("release:minor", "minor"),
        ("release:patch", "patch"),
    ):
        if lbl in normalized_labels:
            explicit_levels.append(lvl)

    if explicit_levels:
        chosen = max(explicit_levels, key=lambda lvl: _BUMP_ORDER[lvl])
        ver = last_tag_version.bump(chosen, target_build, prerelease=prerelease)
        return _result(True, ver, chosen, f"explicit directive/label ({chosen})")

    # 7. Conventional Commits
    if conv_levels:
        chosen = max(conv_levels, key=lambda lvl: _BUMP_ORDER[lvl])
        ver = last_tag_version.bump(chosen, target_build, prerelease=prerelease)
        return _result(True, ver, chosen, f"conventional commits ({chosen})")

    # 8. Default fallback
    ver = last_tag_version.bump("patch", target_build, prerelease=prerelease)
    return _result(True, ver, "patch", "default patch bump")


def _write_github_output(path: Path, info: dict[str, object]) -> None:
    lines = []
    for k, v in info.items():
        val = str(v).lower() if isinstance(v, bool) else str(v)
        lines.append(f"{k}={val}")
    with path.open("a", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")


def self_test() -> None:
    # SemVer parsing and strict validation
    v4 = SemVer.parse("0.1.0+4")
    assert str(v4) == "0.1.0+4"
    assert v4.tag_name == "v0.1.0"
    assert v4.artifact_version == "0.1.0.4"
    assert v4.numeric_version == "0.1.0.4"
    assert not v4.is_prerelease

    pre = SemVer.parse("0.2.0-rc.1+5")
    assert pre.tag_name == "v0.2.0-rc.1"
    assert pre.artifact_version == "0.2.0-rc.1.5"
    assert pre.numeric_version == "0.2.0.5"
    assert pre.is_prerelease

    for bad in ("", "1", "0.1.0.4", "v0.1.0", "01.0.0", "0.1.0-01"):
        try:
            SemVer.parse(bad)
            raise AssertionError(f"expected failure for {bad!r}")
        except ValueError:
            pass

    # SemVer precedence ignores +build
    assert SemVer.parse("0.1.0+5").cmp_precedence(v4) == 0
    assert SemVer.parse("0.1.0-alpha.1+9").cmp_precedence(SemVer.parse("0.1.0-alpha.beta+1")) < 0
    assert SemVer.parse("0.1.0-beta.2+9").cmp_precedence(SemVer.parse("0.1.0+1")) < 0
    assert SemVer.parse("0.1.1+5").cmp_precedence(v4) > 0

    # 1. Initial release uses Cargo.toml directly
    r0 = resolve_release(
        cargo_version=v4,
        last_tag=None,
        last_tag_version=None,
        last_build=0,
        commits=["feat: initial release"],
        pr_labels=[],
    )
    assert r0["should_release"] is True and r0["version"] == "0.1.0+4"

    # 2. Conventional commits: fix -> patch, feat -> minor, !/BREAKING -> major
    r_patch = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["fix: pipe timeout"],
        pr_labels=[],
    )
    assert r_patch["version"] == "0.1.1+5" and r_patch["bump"] == "patch"

    r_minor = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["fix: small tweak", "feat(ui): add Inno installer option"],
        pr_labels=[],
    )
    assert r_minor["version"] == "0.2.0+5" and r_minor["bump"] == "minor"

    r_major_bang = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["feat!: feed protocol v2"],
        pr_labels=[],
    )
    assert r_major_bang["version"] == "1.0.0+5" and r_major_bang["bump"] == "major"

    r_major_footer = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["refactor: config format\n\nBREAKING CHANGE: drop v1 state"],
        pr_labels=[],
    )
    assert r_major_footer["version"] == "1.0.0+5" and r_major_footer["bump"] == "major"

    # 3. PR label / commit directive overrides conventional commits
    r_lbl = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["chore: bump deps"],
        pr_labels=["release:minor"],
    )
    assert r_lbl["version"] == "0.2.0+5" and r_lbl["bump"] == "minor"

    r_directive = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["docs: release prep [major]"],
        pr_labels=["release:patch"],
    )
    assert r_directive["version"] == "1.0.0+5" and r_directive["bump"] == "major"

    # 4. Skip release
    r_skip_commit = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["docs: update README [skip release]"],
        pr_labels=[],
    )
    assert r_skip_commit["should_release"] is False

    r_skip_label = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["feat: hidden"],
        pr_labels=["release:skip"],
    )
    assert r_skip_label["should_release"] is False

    # Newer non-skip commit after older [skip release] commit must still release cleanly
    r_after_skip = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["fix: keep tray pinned", "docs: update README [skip release]"],
        pr_labels=[],
    )
    assert (
        r_after_skip["should_release"] is True
        and r_after_skip["bump"] == "patch"
        and r_after_skip["version"] == "0.1.1+5"
    )

    # Skipped commit must not inflate bump level of subsequent commits
    r_after_skip_feat = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["fix: small tweak", "feat: draft ignored [skip release]"],
        pr_labels=[],
    )
    assert (
        r_after_skip_feat["should_release"] is True
        and r_after_skip_feat["bump"] == "patch"
    )

    # HEAD [skip release] skips even when an earlier commit had changes
    r_head_skip = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["docs: typo [skip release]", "fix: earlier"],
        pr_labels=[],
    )
    assert r_head_skip["should_release"] is False and r_head_skip["bump"] == "skip"

    # 5. Manual Cargo.toml bump preserves version and enforces monotonic build
    r_manual = resolve_release(
        cargo_version=SemVer.parse("0.3.0+4"),
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["chore: manual bump"],
        pr_labels=[],
    )
    assert r_manual["version"] == "0.3.0+5" and r_manual["bump"] == "manual"

    # 6. Prerelease creation & promotion
    r_rc = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["feat: rc"],
        pr_labels=[],
        dispatch_bump="minor",
        prerelease="rc",
    )
    assert r_rc["version"] == "0.2.0-rc.1+5" and r_rc["prerelease"] is True

    r_grad = resolve_release(
        cargo_version=SemVer.parse("0.2.0-rc.1+5"),
        last_tag="v0.2.0-rc.1",
        last_tag_version=SemVer.parse("0.2.0-rc.1+5"),
        last_build=5,
        commits=["fix: finalize"],
        pr_labels=[],
    )
    assert r_grad["version"] == "0.2.0+6" and r_grad["prerelease"] is False

    # 7. Dispatch overrides skip
    r_disp = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["docs: [skip release]"],
        pr_labels=["release:skip"],
        dispatch_version="0.5.0",
    )
    assert r_disp["should_release"] is True and r_disp["version"] == "0.5.0+5"

    # 8. Workflow run build_number overrides +build across all branches
    r_init_bn = resolve_release(
        cargo_version=v4,
        last_tag=None,
        last_tag_version=None,
        last_build=0,
        commits=["feat: initial release"],
        pr_labels=[],
        build_number=1,
    )
    assert r_init_bn["version"] == "0.1.0+1" and r_init_bn["build"] == 1

    r_patch_bn = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["fix: workflow run traceability"],
        pr_labels=[],
        build_number=17,
    )
    assert r_patch_bn["version"] == "0.1.1+17" and r_patch_bn["build"] == 17

    r_manual_bn = resolve_release(
        cargo_version=SemVer.parse("0.3.0+4"),
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=["chore: manual bump"],
        pr_labels=[],
        build_number=25,
    )
    assert r_manual_bn["version"] == "0.3.0+25" and r_manual_bn["build"] == 25

    r_disp_bn = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=[],
        pr_labels=[],
        dispatch_version="0.5.0",
        build_number=30,
    )
    assert r_disp_bn["version"] == "0.5.0+30" and r_disp_bn["build"] == 30

    r_disp_explicit_bn = resolve_release(
        cargo_version=v4,
        last_tag="v0.1.0",
        last_tag_version=v4,
        last_build=4,
        commits=[],
        pr_labels=[],
        dispatch_version="0.5.0+99",
        build_number=30,
    )
    assert r_disp_explicit_bn["version"] == "0.5.0+99" and r_disp_explicit_bn["build"] == 99

    for bad_bn in (0, -1):
        try:
            resolve_release(
                cargo_version=v4,
                last_tag=None,
                last_tag_version=None,
                last_build=0,
                commits=[],
                pr_labels=[],
                build_number=bad_bn,
            )
            raise AssertionError(f"expected failure for build_number={bad_bn}")
        except ValueError:
            pass
    print("OK version.py self-test passed")


def main() -> int:
    parser = argparse.ArgumentParser(description="QuietShift SemVer 2.0.0 release helper")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_cur = sub.add_parser("current", help="Print workspace version from Cargo.toml")
    p_cur.add_argument("--cargo-toml", type=Path, default=CARGO_TOML)

    p_set = sub.add_parser("set-cargo", help="Set [workspace.package].version in Cargo.toml")
    p_set.add_argument("version")
    p_set.add_argument("--cargo-toml", type=Path, default=CARGO_TOML)

    p_res = sub.add_parser("resolve", help="Resolve next release version for CI")
    p_res.add_argument("--repo", type=Path, default=ROOT)
    p_res.add_argument("--cargo-toml", type=Path, default=CARGO_TOML)
    p_res.add_argument("--dispatch-bump", default="")
    p_res.add_argument("--dispatch-version", default="")
    p_res.add_argument("--prerelease", default="")
    p_res.add_argument("--pr-label", action="append", default=[])
    p_res.add_argument("--pr-labels-json", default="")
    p_res.add_argument("--last-build", type=int, default=0)
    p_res.add_argument("--build-number", type=int, default=None)
    p_res.add_argument("--github-output", type=Path)

    sub.add_parser("self-test", help="Run internal SemVer and bump resolution tests")

    args = parser.parse_args()
    if args.cmd == "current":
        print(read_workspace_version(args.cargo_toml))
        return 0
    if args.cmd == "set-cargo":
        set_workspace_version(SemVer.parse(args.version), args.cargo_toml)
        return 0
    if args.cmd == "self-test":
        self_test()
        return 0
    if args.cmd == "resolve":
        labels = list(args.pr_label)
        if args.pr_labels_json.strip():
            labels.extend(json.loads(args.pr_labels_json))
        cargo_ver = read_workspace_version(args.cargo_toml)
        last_tag, last_tag_ver, tag_build = find_latest_release_tag(args.repo)
        commits = read_commits_since(args.repo, last_tag)
        info = resolve_release(
            cargo_version=cargo_ver,
            last_tag=last_tag,
            last_tag_version=last_tag_ver,
            last_build=max(tag_build, args.last_build),
            commits=commits,
            pr_labels=labels,
            dispatch_bump=args.dispatch_bump,
            dispatch_version=args.dispatch_version,
            prerelease=args.prerelease,
            build_number=args.build_number,
        )
        if args.github_output:
            _write_github_output(args.github_output, info)
        print(json.dumps(info, indent=2))
        return 0
    return 1


if __name__ == "__main__":
    sys.exit(main())
