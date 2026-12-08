import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile

REPO_ROOT = Path(__file__).resolve().parent.parent
FRONTEND_DIR = REPO_ROOT / "frontend"
BACKEND_DIR = REPO_ROOT / "backend"
DIST_DIR = REPO_ROOT / "dist"
SEMVER_PATTERN = re.compile(r"^(\d+)\.(\d+)\.(\d+)(?:[-+][0-9A-Za-z.-]+)?$")
MAX_RETAINED_OLD_VERSIONS = 10


def parse_semver(version: str) -> tuple[int, int, int, str]:
    match = SEMVER_PATTERN.match(version.strip())
    if not match:
        raise ValueError(f"版本号不合法，仅支持语义化版本：{version}")
    return (int(match.group(1)), int(match.group(2)), int(match.group(3)), version.strip())


def prune_old_dist_archives(
    dist_directory: Path,
    archive_prefix: str,
    *,
    active_version: str,
    max_old_versions: int = MAX_RETAINED_OLD_VERSIONS,
) -> list[Path]:
    if max_old_versions < 0:
        raise ValueError("保留的旧版本数量不能小于 0。")
    prefix = f"{archive_prefix}-"
    suffix = ".tnpkg"
    archives_by_version: dict[str, Path] = {}
    for file_path in dist_directory.iterdir():
        if not file_path.is_file():
            continue
        name = file_path.name
        if not name.startswith(prefix) or not name.endswith(suffix):
            continue
        candidate_version = name[len(prefix) : -len(suffix)]
        if not SEMVER_PATTERN.match(candidate_version):
            continue
        archives_by_version[candidate_version] = file_path

    old_versions = sorted(
        (version for version in archives_by_version if version != active_version),
        key=parse_semver,
        reverse=True,
    )
    retained = {active_version, *old_versions[:max_old_versions]}
    removed: list[Path] = []
    for version in old_versions:
        if version in retained:
            continue
        target_path = archives_by_version[version]
        target_path.unlink()
        removed.append(target_path)
    return removed


def compute_sha256(file_path: Path) -> str:
    digest = hashlib.sha256()
    with file_path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def build_frontend() -> None:
    npm_cmd = shutil.which("npm.cmd") or shutil.which("npm")
    if not npm_cmd:
        raise RuntimeError("未找到 npm 可执行文件，无法构建插件前端。")
    subprocess.run([npm_cmd, "run", "build"], cwd=str(FRONTEND_DIR), check=True)


def add_directory_to_tar(tar: tarfile.TarFile, source_dir: Path, archive_prefix: str) -> None:
    for item in sorted(source_dir.rglob("*")):
        if "__pycache__" in item.parts or item.suffix in {".pyc", ".pyo"}:
            continue
        if item.is_dir():
            continue
        relative_path = item.relative_to(source_dir).as_posix()
        tar.add(item, arcname=f"{archive_prefix}/{relative_path}")


def package_plugin(
    skip_frontend_build: bool = False,
    download_base_url: str = "",
    max_old_versions: int = MAX_RETAINED_OLD_VERSIONS,
) -> Path:
    manifest_path = REPO_ROOT / "plugin.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    plugin_id = manifest["id"]
    version = manifest["version"]

    if not skip_frontend_build:
        build_frontend()

    frontend_dist = FRONTEND_DIR / "dist"
    if not (frontend_dist / "index.js").exists():
        raise RuntimeError("前端产物 frontend/dist/index.js 不存在，请先构建前端。")

    DIST_DIR.mkdir(parents=True, exist_ok=True)
    archive_name = f"tasknexus-plugin-lark-{version}.tnpkg"
    archive_path = DIST_DIR / archive_name

    with tarfile.open(archive_path, "w:gz") as tar:
        tar.add(manifest_path, arcname="plugin.json")
        add_directory_to_tar(tar, BACKEND_DIR, "backend")
        add_directory_to_tar(tar, frontend_dist, "frontend/dist")

    sha256 = compute_sha256(archive_path)
    base_url = download_base_url.rstrip("/")
    download_url = f"{base_url}/{archive_name}" if base_url else archive_name

    registry = {
        "schema_version": 1,
        "plugins": [
            {
                "id": plugin_id,
                "name": manifest["name"],
                "description": manifest.get("description", ""),
                "author": manifest.get("author", ""),
                "homepage": manifest.get("homepage", ""),
                "icon": manifest.get("icon", "icon-[ri--message-3-line]"),
                "versions": [
                    {
                        "version": version,
                        "min_platform_version": manifest.get("min_platform_version", "1.0.0"),
                        "sdk_version": manifest.get("sdk_version", "^2.1.0"),
                        "download_url": download_url,
                        "sha256": sha256,
                    }
                ],
            }
        ],
    }
    registry_path = DIST_DIR / "registry.json"
    registry_path.write_text(
        json.dumps(registry, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
        newline="\n",
    )

    pruned = prune_old_dist_archives(
        DIST_DIR,
        "tasknexus-plugin-lark",
        active_version=version,
        max_old_versions=max_old_versions,
    )

    print(f"Packaged: {archive_path}")
    print(f"SHA256:   {sha256}")
    print(f"Registry: {registry_path}")
    if pruned:
        print(f"Pruned:   {', '.join(item.name for item in pruned)}")
    return archive_path


def main() -> int:
    parser = argparse.ArgumentParser(description="Build TaskNexus Lark .tnpkg plugin package")
    parser.add_argument("--skip-frontend-build", action="store_true")
    parser.add_argument("--download-base-url", default="")
    parser.add_argument("--max-old-versions", type=int, default=MAX_RETAINED_OLD_VERSIONS)
    arguments = parser.parse_args()
    package_plugin(
        skip_frontend_build=arguments.skip_frontend_build,
        download_base_url=arguments.download_base_url,
        max_old_versions=arguments.max_old_versions,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
