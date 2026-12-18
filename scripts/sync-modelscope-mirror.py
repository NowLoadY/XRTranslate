#!/usr/bin/env python3
"""
Sync pinned XRTranslate runtime archives and catalog models to a ModelScope
mirror repository (`NowLoadY/XRTranslate-Mirror` by default) using the exact
paths expected by `xrtranslate-download`.

Usage:
    # Preview all files that will be mirrored:
    python scripts/sync-modelscope-mirror.py --dry-run

    # Sync runtime archives + default-tier models (recommended):
    set MODELSCOPE_API_TOKEN=your_token
    python scripts/sync-modelscope-mirror.py --runtime --tier-defaults

    # Sync specific model IDs or all models:
    python scripts/sync-modelscope-mirror.py --models qwen3-asr-gguf hunyuan-mt-gguf
    python scripts/sync-modelscope-mirror.py --runtime --all-models
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable


ROOT = Path(__file__).resolve().parent.parent
CONFIG_PATH = ROOT / "config.json"
CATALOG_PATH = ROOT / "crates" / "xrtranslate-assets" / "model_catalog.json"
ENV_TOKEN_PATH = Path(__file__).resolve().parent / ".env.modelscope"


def load_local_token() -> str:
    if env_val := os.environ.get("MODELSCOPE_API_TOKEN", "").strip():
        return env_val
    if ENV_TOKEN_PATH.is_file():
        for line in ENV_TOKEN_PATH.read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            if line.startswith("MODELSCOPE_API_TOKEN="):
                return line.split("=", 1)[1].strip().strip('"').strip("'")
            return line
    return ""


@dataclass(frozen=True)
class MirrorItem:
    mirror_path: str
    official_url: str
    expected_bytes: int
    category: str
    local_hint: Path | None = None


def collect_runtime_items(config: dict) -> list[MirrorItem]:
    items: list[MirrorItem] = []
    seen: set[str] = set()

    def add(url: str, name: str | None, expected_bytes: int | None) -> None:
        if not url or not url.startswith("https://"):
            return
        filename = name or Path(urllib.parse.urlparse(url).path).name
        if not filename:
            return
        mirror_path = f"runtime/{filename}"
        if mirror_path in seen:
            return
        seen.add(mirror_path)
        items.append(
            MirrorItem(
                mirror_path=mirror_path,
                official_url=url,
                expected_bytes=int(expected_bytes or 0),
                category="runtime",
            )
        )

    mm = config.get("model_manager", {})
    for dl in mm.get("llama_cpp", {}).get("downloads", []):
        add(dl.get("url", ""), dl.get("name"), dl.get("bytes"))

    ort = mm.get("onnxruntime", {})
    for section in (
        "cpu_downloads",
        "downloads",
        "cuda_dependency_downloads",
        "cudnn_downloads",
    ):
        for dl in ort.get(section, []):
            add(dl.get("url", ""), dl.get("name"), dl.get("bytes"))

    for entry in mm.get("bundled_models", []):
        if isinstance(entry, dict):
            url = entry.get("url", "")
            # For archive-backed bundled models (e.g. win/linux zip), use the archive filename from URL
            # so Windows and Linux zips never collide under runtime/.
            name = (
                Path(urllib.parse.urlparse(url).path).name
                if entry.get("archive_entry")
                else entry.get("name")
            )
            add(url, name, entry.get("bytes"))

    return items


def collect_model_items(
    catalog: list[dict],
    *,
    tier_defaults: bool,
    all_models: bool,
    model_ids: set[str],
) -> list[MirrorItem]:
    items: list[MirrorItem] = []
    for entry in catalog:
        mid = entry["id"]
        selected = (
            all_models
            or (tier_defaults and entry.get("tier_default"))
            or (mid in model_ids)
        )
        if not selected:
            continue

        source = entry.get("source") or {}
        repo = source.get("repository", "")
        rev = source.get("revision", "main")
        remote_dir = source.get("remote_directory", "").strip("/")
        overrides: dict[str, str] = {}
        for o in source.get("file_overrides", []):
            if not isinstance(o, dict):
                continue
            if "DirectUrl" in o and isinstance(o["DirectUrl"], dict):
                du = o["DirectUrl"]
                if "relative_path" in du and "url" in du:
                    overrides[du["relative_path"]] = du["url"]
            elif "HuggingFace" in o and isinstance(o["HuggingFace"], dict):
                hf = o["HuggingFace"]
                if "relative_path" in hf and "repository" in hf and "remote_path" in hf:
                    hf_rev = hf.get("revision", "main")
                    overrides[hf["relative_path"]] = (
                        f"https://huggingface.co/{hf['repository']}/resolve/{hf_rev}/{hf['remote_path']}"
                    )
            elif "relative_path" in o and "url" in o:
                overrides[o["relative_path"]] = o["url"]

        archive = source.get("archive")
        archived_paths: set[str] = set()
        if isinstance(archive, dict) and archive.get("url"):
            filename = archive.get("filename") or Path(
                urllib.parse.urlparse(archive["url"]).path
            ).name
            items.append(
                MirrorItem(
                    mirror_path=f"models/{mid}/{filename}",
                    official_url=archive["url"],
                    expected_bytes=int(archive.get("bytes", 0)),
                    category=f"model:{mid}",
                )
            )
            for mapped in archive.get("entries", []):
                if isinstance(mapped, dict) and "relative_path" in mapped:
                    archived_paths.add(mapped["relative_path"])

        rel_dir = entry.get("relative_directory", "")
        for req in entry.get("required_files", []):
            rel_path = req["relative_path"]
            if rel_path in archived_paths:
                continue
            if rel_path in overrides:
                url = overrides[rel_path]
            elif repo:
                remote_rel = f"{remote_dir}/{rel_path}" if remote_dir else rel_path
                url = f"https://huggingface.co/{repo}/resolve/{rev}/{remote_rel}"
            else:
                continue
            local_hint = (ROOT / "models" / rel_dir / rel_path) if rel_dir else None
            items.append(
                MirrorItem(
                    mirror_path=f"models/{mid}/{rel_path}",
                    official_url=url,
                    expected_bytes=int(req.get("bytes", 0)),
                    category=f"model:{mid}",
                    local_hint=local_hint,
                )
            )
    return items


def download_to_cache(item: MirrorItem, cache_dir: Path) -> tuple[Path, bool]:
    """Returns `(local_path, is_temp_cache_file)`."""
    if item.local_hint and item.local_hint.is_file():
        if item.expected_bytes == 0 or item.local_hint.stat().st_size == item.expected_bytes:
            print(f"  Using local file {item.local_hint}")
            return item.local_hint, False

    dest = cache_dir / item.mirror_path
    dest.parent.mkdir(parents=True, exist_ok=True)
    if dest.is_file() and (
        item.expected_bytes == 0 or dest.stat().st_size == item.expected_bytes
    ):
        return dest, True

    part = dest.with_suffix(dest.suffix + ".part")
    last_err: Exception | None = None
    for attempt in range(1, 4):
        try:
            existing_size = part.stat().st_size if part.is_file() else 0
            headers = {"User-Agent": "XRTranslate-Mirror-Sync/1.0"}
            if existing_size > 0 and (
                item.expected_bytes == 0 or existing_size < item.expected_bytes
            ):
                headers["Range"] = f"bytes={existing_size}-"
            else:
                existing_size = 0
            print(
                f"  Downloading (attempt {attempt}) {item.official_url}"
                + (f" (resume from {format_mb(existing_size)})" if existing_size else "")
            )
            req = urllib.request.Request(item.official_url, headers=headers)
            with urllib.request.urlopen(req, timeout=90) as resp:
                mode = "ab" if resp.status == 206 and existing_size > 0 else "wb"
                with open(part, mode) as out:
                    while True:
                        chunk = resp.read(1024 * 1024)
                        if not chunk:
                            break
                        out.write(chunk)
            actual = part.stat().st_size
            if item.expected_bytes and actual != item.expected_bytes:
                part.unlink(missing_ok=True)
                raise RuntimeError(
                    f"Size mismatch for {item.mirror_path}: expected {item.expected_bytes}, got {actual}"
                )
            part.replace(dest)
            return dest, True
        except Exception as exc:
            last_err = exc
            print(f"  Download attempt {attempt} failed: {exc}")
    raise RuntimeError(f"Failed to download {item.mirror_path}: {last_err}")


def format_mb(num_bytes: int) -> str:
    return f"{num_bytes / (1024 * 1024):.1f} MB"


def build_readme(repo_id: str, items: list[MirrorItem]) -> str:
    runtime_items = [i for i in items if i.category == "runtime"]
    model_groups: dict[str, list[MirrorItem]] = {}
    for item in items:
        if item.category.startswith("model:"):
            mid = item.category.split(":", 1)[1]
            model_groups.setdefault(mid, []).append(item)

    lines = [
        "---",
        "license: apache-2.0",
        "---",
        "",
        "# XRTranslate Mirror Repository",
        "",
        f"中国大陆官方高速镜像仓库（`{repo_id}`），供 [XRTranslate](https://github.com/NowLoadY/XRTranslate) 客户端在启用镜像源时使用。",
        "",
        "## 目录结构",
        "",
        "- `runtime/` — `llama.cpp`、`ONNX Runtime`、`CUDA` / `cuFFT` / `cuDNN` 等运行库与依赖包",
        "- `models/<model-id>/` — 客户端模型目录中的全部模型权重与附件",
        "",
        f"## 运行库与 CUDA 依赖（{len(runtime_items)} 项）",
        "",
        "| 文件路径 | 大小 |",
        "| :--- | ---: |",
    ]
    for item in runtime_items:
        lines.append(f"| `{item.mirror_path}` | {format_mb(item.expected_bytes)} |")
    lines.extend(["", f"## 模型资源（{len(model_groups)} 组）", "", "| 模型 ID | 文件数 | 总大小 |", "| :--- | ---: | ---: |"])
    for mid, group in sorted(model_groups.items()):
        total_b = sum(g.expected_bytes for g in group)
        lines.append(f"| `{mid}` | {len(group)} | {format_mb(total_b)} |")
    lines.append("")
    return "\n".join(lines)


def main(argv: Iterable[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Sync XRTranslate assets to ModelScope mirror.")
    parser.add_argument("--repo", help="Override ModelScope repo ID (default from config.json)")
    parser.add_argument("--token", default=load_local_token())
    parser.add_argument("--runtime", action="store_true", help="Include pinned runtime archives")
    parser.add_argument("--tier-defaults", action="store_true", help="Include default-tier models")
    parser.add_argument("--all-models", action="store_true", help="Include every catalog model")
    parser.add_argument("--models", nargs="*", default=[], help="Specific model IDs to include")
    parser.add_argument("--cache-dir", default=str(ROOT / "target" / "mirror-cache"))
    parser.add_argument(
        "--cleanup-cache",
        action="store_true",
        help="Delete temporary cached file immediately after each upload succeeds",
    )
    parser.add_argument("--dry-run", action="store_true", help="Print plan without downloading/uploading")
    args = parser.parse_args(list(argv) if argv is not None else None)

    config = json.loads(CONFIG_PATH.read_text(encoding="utf-8"))
    catalog = json.loads(CATALOG_PATH.read_text(encoding="utf-8"))
    repo_id = (
        args.repo
        or config.get("model_manager", {}).get("china_modelscope_repo")
        or "NowLoadYCN/XRTranslate-Mirror"
    )

    include_runtime = args.runtime or (
        not args.tier_defaults and not args.all_models and not args.models
    )
    items: list[MirrorItem] = []
    if include_runtime:
        items.extend(collect_runtime_items(config))
    items.extend(
        collect_model_items(
            catalog,
            tier_defaults=args.tier_defaults,
            all_models=args.all_models,
            model_ids=set(args.models),
        )
    )

    total_bytes = sum(item.expected_bytes for item in items)
    print(f"Target ModelScope repo: {repo_id}")
    print(f"Selected {len(items)} artifact(s), total {format_mb(total_bytes)}:")
    for item in items:
        size_str = format_mb(item.expected_bytes) if item.expected_bytes else "unknown"
        print(f"  [{item.category}] {item.mirror_path} ({size_str})")
        print(f"    <- {item.official_url}")

    if args.dry_run:
        return 0

    if not args.token:
        print(
            "Error: ModelScope API token required. Pass --token or set MODELSCOPE_API_TOKEN.",
            file=sys.stderr,
        )
        return 2

    try:
        from modelscope.hub.api import HubApi
    except ImportError:
        print(
            "Error: `modelscope` package not installed. Run: pip install modelscope",
            file=sys.stderr,
        )
        return 2

    api = HubApi()
    api.login(args.token)
    # Ensure public ModelScope repository exists
    try:
        existing_files = {
            f["Path"]: int(f.get("Size") or 0)
            for f in (api.get_model_files(repo_id, recursive=True) or [])
            if isinstance(f, dict) and "Path" in f
        }
    except Exception:
        print(f"Repository {repo_id} not found; creating public ModelScope repo...")
        api.create_model(
            model_id=repo_id,
            visibility=5,  # 5 = Public on ModelScope
            license="Apache License 2.0",
            chinese_name="XRTranslate 镜像资源仓库",
        )
        existing_files = {}

    cache_dir = Path(args.cache_dir)
    failures: list[tuple[str, str]] = []

    for idx, item in enumerate(items, 1):
        remote_size = existing_files.get(item.mirror_path)
        if remote_size is not None and (
            item.expected_bytes == 0 or remote_size == item.expected_bytes
        ):
            print(f"[{idx}/{len(items)}] Skipping already synced: {item.mirror_path}")
            continue
        try:
            local_file, is_temp = download_to_cache(item, cache_dir)
            print(f"[{idx}/{len(items)}] Uploading {item.mirror_path} -> modelscope.cn/models/{repo_id} ...")
            api.upload_file(
                path_or_fileobj=str(local_file),
                path_in_repo=item.mirror_path,
                repo_id=repo_id,
                repo_type="model",
                commit_message=f"sync {item.mirror_path}",
            )
            if args.cleanup_cache and is_temp:
                local_file.unlink(missing_ok=True)
        except Exception as exc:
            print(f"[{idx}/{len(items)}] FAILED {item.mirror_path}: {exc}", file=sys.stderr)
            failures.append((item.mirror_path, str(exc)))

    readme_path = cache_dir / "README.md"
    readme_path.parent.mkdir(parents=True, exist_ok=True)
    readme_path.write_text(build_readme(repo_id, items), encoding="utf-8")
    print(f"Uploading organized README.md -> modelscope.cn/models/{repo_id} ...")
    api.upload_file(
        path_or_fileobj=str(readme_path),
        path_in_repo="README.md",
        repo_id=repo_id,
        repo_type="model",
        commit_message="update mirror README index",
    )

    if failures:
        print(f"\nCompleted with {len(failures)} failure(s):", file=sys.stderr)
        for path, err in failures:
            print(f"  - {path}: {err}", file=sys.stderr)
        return 1

    print("Mirror sync complete.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
