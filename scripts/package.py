"""Create signed portable, channel, installer, and GitHub Release assets."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import zipfile

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "target/release"
FILES = ("runtime.exe", "panel.exe", "bridge.exe")

sys.path.insert(0, str(Path(__file__).resolve().parent))
from version import SemVer, read_workspace_version  # noqa: E402


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def write_sha256_sidecar(path: Path) -> str:
    digest = sha256_file(path)
    sidecar = Path(f"{path}.sha256")
    sidecar.write_text(f"{digest}  {path.name}\n", encoding="ascii")
    return digest


def find_iscc() -> Path | None:
    candidates: list[Path] = []
    if env_iscc := os.environ.get("ISCC"):
        candidates.append(Path(env_iscc))
    for cmd in ("ISCC.exe", "iscc"):
        if found := shutil.which(cmd):
            candidates.append(Path(found))
    candidates.extend(
        [
            Path(r"C:\Program Files (x86)\Inno Setup 6\ISCC.exe"),
            Path(r"C:\Program Files\Inno Setup 6\ISCC.exe"),
            Path.home() / r"AppData\Local\Programs\Inno Setup 6\ISCC.exe",
        ]
    )
    for cand in candidates:
        if cand.is_file():
            return cand
    return None


def publish(args: argparse.Namespace) -> None:
    root = (ROOT / args.output).resolve()
    if not root.is_relative_to(ROOT) or root == ROOT:
        raise ValueError("output must be within workspace")

    ver = SemVer.parse(args.version) if args.version else read_workspace_version()
    v = str(ver)
    artifact_ver = ver.artifact_version
    numeric_ver = ver.numeric_version

    folder = root / "QuietShift"
    stage = root / "publish" / v
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir(exist_ok=True, parents=True)

    pub = BIN / "qs-publish.exe"
    key = (ROOT / args.key).resolve()
    if key.is_relative_to(root):
        raise ValueError("Keep the signing key outside the published files")
    key.parent.mkdir(parents=True, exist_ok=True)
    if not key.exists():
        subprocess.run([pub, "keygen", "--out", key], check=True, stdout=subprocess.DEVNULL)
    pk = subprocess.check_output([pub, "pubkey", "--key", key], text=True).strip()
    assert len(pk) == 64 and int(pk, 16) > 0

    for item in FILES:
        shutil.copy2(BIN / item, stage / item)
    shutil.copy2(ROOT / "assets/agents.json", stage / "agents.json")

    if args.rules_only:
        base_ver = args.base_version
        if not base_ver:
            state_path = folder / "state/versions.json"
            if state_path.is_file():
                base_ver = json.loads(state_path.read_text(encoding="utf-8"))["active"]
            else:
                subdirs = sorted((folder / "versions").iterdir())
                if not subdirs:
                    raise RuntimeError("no existing version found for --rules-only")
                base_ver = subdirs[0].name
        for item in FILES:
            shutil.copy2(folder / "versions" / base_ver / item, stage / item)
        rules = json.loads((stage / "agents.json").read_text(encoding="utf-8"))
        rules["games"].append("example-fixture.exe")
        (stage / "agents.json").write_text(json.dumps(rules), encoding="utf-8")

    if args.bad_boot:
        (stage / "runtime.exe").write_bytes(b"not an executable - test only")

    feed = root / "channel"
    pub_cmd = [
        pub,
        "publish",
        "--input",
        stage,
        "--key",
        key,
        "--feed",
        feed,
        "--version",
        v,
    ]
    if args.ttl_secs is not None:
        pub_cmd.extend(["--ttl-secs", str(args.ttl_secs)])
    subprocess.run(pub_cmd, check=True)

    manifest_path = feed / "releases" / v / "manifest.json"
    envelope = json.loads(manifest_path.read_text(encoding="utf-8"))
    payload = json.loads(envelope["payload"])

    if args.feed_only:
        return

    release = folder / "versions" / v
    if release.exists():
        shutil.rmtree(release)
    release.mkdir(parents=True)
    for f in stage.iterdir():
        shutil.copy2(f, release / f.name)
    shutil.copy2(manifest_path, release / "manifest.json")

    (folder / "publisher.pub").write_text(pk + "\n", encoding="ascii")
    (folder / "state").mkdir(exist_ok=True)
    (folder / "state/versions.json").write_text(
        json.dumps({"active": v, "previous": None, "highest": v}, indent=2),
        encoding="utf-8",
    )
    for name in ("QuietShift.exe", "qs.exe"):
        shutil.copy2(BIN / name, folder / name)

    default_feed = args.default_feed.strip()
    if default_feed:
        (folder / "default-feed.txt").write_text(default_feed + "\n", encoding="utf-8")

    shutil.copytree(ROOT / "skills", folder / "skills", dirs_exist_ok=True)
    for f in ("README.md", "THIRD-PARTY-NOTICES.txt", "MCP.md"):
        if (ROOT / f).exists():
            shutil.copy2(ROOT / f, folder / f)

    if not args.bad_boot:
        subprocess.run([folder / "qs.exe", "verify"], check=True)

    # 1. Portable archive
    portable_zip = root / f"QuietShift-win64-v{artifact_ver}-portable.zip"
    with zipfile.ZipFile(portable_zip, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for f in sorted(folder.rglob("*")):
            if f.is_file():
                archive.write(f, f.relative_to(root))
    portable_digest = write_sha256_sidecar(portable_zip)

    # 2. Hot-update channel archive
    channel_zip = root / f"QuietShift-win64-v{artifact_ver}-channel.zip"
    unique_shas = sorted({item["sha256"] for item in payload["files"]})
    with zipfile.ZipFile(channel_zip, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        archive.write(feed / "latest.json", "channel/latest.json")
        archive.write(manifest_path, f"channel/releases/{v}/manifest.json")
        for sha in unique_shas:
            archive.write(feed / "blobs" / sha, f"channel/blobs/{sha}")
    channel_digest = write_sha256_sidecar(channel_zip)

    # 3. Inno Setup installer
    setup_exe: Path | None = None
    setup_digest: str | None = None
    if not args.no_installer:
        iscc = find_iscc()
        if iscc is None:
            if args.require_installer:
                raise FileNotFoundError(
                    "ISCC.exe (Inno Setup 6) not found, required by --require-installer"
                )
            print("[package] Inno Setup 6 (ISCC.exe) not found; skipping installer build")
        else:
            iss_path = ROOT / "packaging/QuietShift.iss"
            subprocess.run(
                [
                    str(iscc),
                    f"/DAppVersion={v}",
                    f"/DArtifactVersion={artifact_ver}",
                    f"/DAppNumericVersion={numeric_ver}",
                    f"/DSourceDir={folder}",
                    f"/DOutputDir={root}",
                    str(iss_path),
                ],
                check=True,
            )
            setup_exe = root / f"QuietShift-win64-v{artifact_ver}-setup.exe"
            if not setup_exe.is_file():
                raise FileNotFoundError(f"expected installer was not produced: {setup_exe}")
            setup_digest = write_sha256_sidecar(setup_exe)

    # 4. Flat GitHub Release assets directory
    assets_dir = root / "release-assets"
    if assets_dir.exists():
        shutil.rmtree(assets_dir)
    assets_dir.mkdir(parents=True)

    checksums: list[tuple[str, str]] = []
    if setup_exe is not None and setup_digest is not None:
        shutil.copy2(setup_exe, assets_dir / setup_exe.name)
        checksums.append((setup_digest, setup_exe.name))
    shutil.copy2(portable_zip, assets_dir / portable_zip.name)
    checksums.append((portable_digest, portable_zip.name))
    shutil.copy2(channel_zip, assets_dir / channel_zip.name)
    checksums.append((channel_digest, channel_zip.name))

    latest_copy = assets_dir / "latest.json"
    shutil.copy2(feed / "latest.json", latest_copy)
    checksums.append((sha256_file(latest_copy), latest_copy.name))

    for sha in unique_shas:
        blob_name = f"blob-{sha}"
        blob_dest = assets_dir / blob_name
        shutil.copy2(feed / "blobs" / sha, blob_dest)
        checksums.append((sha, blob_name))

    checksums.sort(key=lambda item: item[1])
    (assets_dir / "SHA256SUMS.txt").write_text(
        "".join(f"{digest}  {name}\n" for digest, name in checksums),
        encoding="ascii",
    )

    lines = [
        f"# QuietShift {v}",
        "",
        f"- **SemVer**: `{v}`",
        f"- **Git Tag**: `{ver.tag_name}`",
        f"- **Windows PE Version**: `{numeric_ver}`",
    ]
    if run_number := os.environ.get("GITHUB_RUN_NUMBER", "").strip():
        server = os.environ.get("GITHUB_SERVER_URL", "").strip()
        repo = os.environ.get("GITHUB_REPOSITORY", "").strip()
        run_id = os.environ.get("GITHUB_RUN_ID", "").strip()
        if server and repo and run_id:
            lines.append(
                f"- **Workflow Run**: [#{run_number}]({server}/{repo}/actions/runs/{run_id})"
            )
        else:
            lines.append(f"- **Workflow Run**: `#{run_number}`")
    lines.extend(
        [
            "",
            "## Packages",
            "",
        ]
    )
    if setup_exe is not None and setup_digest is not None:
        lines.append(
            f"- **Installer**: `{setup_exe.name}` (`sha256: {setup_digest}`)"
        )
    lines.extend(
        [
            f"- **Portable**: `{portable_zip.name}` (`sha256: {portable_digest}`)",
            f"- **Channel Archive**: `{channel_zip.name}` (`sha256: {channel_digest}`)",
            "",
            "## Hot-Update Modules",
            "",
            "| Module | Size (bytes) | SHA-256 | Release Blob Asset |",
            "|---|---:|---|---|",
        ]
    )
    for item in payload["files"]:
        lines.append(
            f"| `{item['name']}` | {item['size']} | `{item['sha256']}` | `blob-{item['sha256']}` |"
        )
    if default_feed:
        lines.extend(
            [
                "",
                "## Hot-Update Feed URL",
                "",
                f"`{default_feed}`",
            ]
        )
    (assets_dir / "release-notes.md").write_text("\n".join(lines) + "\n", encoding="utf-8")

    print(str(portable_zip), portable_digest)
    print(str(channel_zip), channel_digest)
    if setup_exe is not None and setup_digest is not None:
        print(str(setup_exe), setup_digest)


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("--output", default="dist")
    p.add_argument("--key", default="private/publisher.key")
    p.add_argument("--version", default="")
    p.add_argument("--ttl-secs", type=int)
    p.add_argument("--default-feed", default="")
    p.add_argument("--base-version", default="")
    for flag in ("feed-only", "bad-boot", "rules-only", "require-installer", "no-installer"):
        p.add_argument("--" + flag, action="store_true")
    publish(p.parse_args())
