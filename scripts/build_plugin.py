import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile

REPO_ROOT = Path(__file__).resolve().parent.parent
FRONTEND_DIR = REPO_ROOT / "frontend"
BACKEND_DIR = REPO_ROOT / "backend"
DIST_DIR = REPO_ROOT / "dist"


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


def package_plugin(skip_frontend_build: bool = False, download_base_url: str = "") -> Path:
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

    print(f"Packaged: {archive_path}")
    print(f"SHA256:   {sha256}")
    print(f"Registry: {registry_path}")
    return archive_path


def main() -> int:
    parser = argparse.ArgumentParser(description="Build TaskNexus Lark .tnpkg plugin package")
    parser.add_argument("--skip-frontend-build", action="store_true")
    parser.add_argument("--download-base-url", default="")
    arguments = parser.parse_args()
    package_plugin(
        skip_frontend_build=arguments.skip_frontend_build,
        download_base_url=arguments.download_base_url,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
