#!/usr/bin/env python3
"""Decompile and inventory Rusty Blox Vulkan SPIR-V captures."""

from __future__ import annotations

import argparse
import collections
import concurrent.futures
import csv
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys


def command_path(option: str | None, fallback: str) -> str:
    candidate = option or shutil.which(fallback)
    if not candidate:
        raise SystemExit(f"required tool not found: {fallback}")
    return candidate


def run_tool(args: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(args, capture_output=True, text=True, check=False)


def summarize_interface(entries: list[dict]) -> str:
    return "; ".join(
        f"{entry.get('location', '-')}: {entry.get('type', '?')} {entry.get('name', '?')}"
        for entry in entries
    )


def summarize_resources(reflection: dict) -> str:
    result = []
    for group in (
        "textures",
        "images",
        "separate_images",
        "separate_samplers",
        "storage_images",
        "ubos",
        "ssbos",
        "push_constants",
        "subpass_inputs",
    ):
        for entry in reflection.get(group, []):
            descriptor = f"set{entry.get('set', '-')}/binding{entry.get('binding', '-')}"
            type_name = entry.get("type", "?")
            if entry.get("format"):
                type_name += f"[{entry['format']}]"
            if group in ("ubos", "ssbos", "push_constants"):
                type_name += f"[{entry.get('block_size', '?')}B]"
            result.append(
                f"{group}:{descriptor} {type_name} {entry.get('name', '?')}"
            )
    return "; ".join(result)


def clear_generated(directory: Path) -> None:
    for name in ("glsl", "spirv", "reflection"):
        target = directory / name
        if target.exists():
            shutil.rmtree(target)
        target.mkdir(parents=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--shader-dir",
        type=Path,
        default=Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share"))
        / "rusty-blox/shaders",
        help="directory containing shader-*.spv captures",
    )
    parser.add_argument("--output", type=Path, help="analysis output directory (default: SHADER_DIR/analysis)")
    parser.add_argument("--spirv-dis", help="path to spirv-dis")
    parser.add_argument("--spirv-cross", help="path to spirv-cross")
    parser.add_argument("--jobs", type=int, default=min(8, os.cpu_count() or 1))
    args = parser.parse_args()

    shader_dir = args.shader_dir.expanduser().resolve()
    output = (args.output or shader_dir / "analysis").expanduser().resolve()
    disassembler = command_path(args.spirv_dis, "spirv-dis")
    cross = command_path(args.spirv_cross, "spirv-cross")
    captures = sorted(shader_dir.glob("shader-*.spv"))
    if not captures:
        raise SystemExit(f"no shader-*.spv files in {shader_dir}")

    groups: dict[str, list[Path]] = {}
    for path in captures:
        digest = path.stem.rsplit("-", 1)[-1]
        groups.setdefault(digest, []).append(path)
    output.mkdir(parents=True, exist_ok=True)
    clear_generated(output)
    ordered_groups = sorted(
        groups.items(), key=lambda item: min(int(p.stem.split("-")[1]) for p in item[1])
    )

    def analyze(indexed_item: tuple[int, tuple[str, list[Path]]]) -> dict:
        index, (digest, paths) = indexed_item
        binary = paths[0]
        base = f"{index:04d}-{digest}"
        reflection_result = run_tool([cross, str(binary), "--reflect"])
        disassembly_result = run_tool([disassembler, str(binary)])
        if reflection_result.returncode != 0:
            return {"digest": digest, "binary": binary, "paths": paths,
                    "error": reflection_result.stderr.strip()}
        if disassembly_result.returncode != 0:
            return {"digest": digest, "binary": binary, "paths": paths,
                    "error": disassembly_result.stderr.strip()}
        reflection = json.loads(reflection_result.stdout)
        mode = (reflection.get("entryPoints") or [{}])[0].get("mode", "unknown")
        workgroup = (reflection.get("entryPoints") or [{}])[0].get("workgroup_size")
        suffix = {"frag": "frag", "vert": "vert", "comp": "comp"}.get(mode, "glsl")
        converted = run_tool([cross, str(binary)])
        glsl_name = f"{base}.{suffix}" if converted.returncode == 0 else ""
        if glsl_name:
            (output / "glsl" / glsl_name).write_text(converted.stdout)
        asm_name = f"{base}.spvasm"
        (output / "spirv" / asm_name).write_text(disassembly_result.stdout)
        reflection_name = f"{base}.json"
        (output / "reflection" / reflection_name).write_text(
            json.dumps(reflection, indent=2) + "\n"
        )
        assembly = disassembly_result.stdout
        texture_samples = len(re.findall(r"\bOpImageSample\w*\b", assembly))
        image_reads = len(re.findall(
            r"\bOpImage(?:Sample\w*|Gather|DrefGather|Fetch|Read)\b", assembly
        ))
        image_writes = len(re.findall(r"\bOpImageWrite\b", assembly))
        arithmetic = len(re.findall(
            r"\bOp(?:FAdd|FSub|FMul|FDiv|FRem|FMod|IAdd|ISub|IMul|UDiv|SDiv|Dot|MatrixTimes\w*|VectorTimes\w*|ExtInst)\b",
            assembly,
        ))
        branches = len(re.findall(r"\bOpBranchConditional\b", assembly))
        loops = len(re.findall(r"\bOpLoopMerge\b", assembly))
        static_score = image_reads * 24 + image_writes * 8 + arithmetic + branches * 2 + loops * 8
        first = min(int(path.stem.split("-")[1]) for path in paths)
        last = max(int(path.stem.split("-")[1]) for path in paths)
        return {
            "digest": digest,
            "binary": binary,
            "paths": paths,
            "mode": mode,
            "workgroup_size": "x".join(map(str, workgroup)) if workgroup else "",
            "bytes": binary.stat().st_size,
            "captures": len(paths),
            "first": first,
            "last": last,
            "texture_samples": texture_samples,
            "image_reads": image_reads,
            "image_writes": image_writes,
            "arithmetic": arithmetic,
            "branches": branches,
            "loops": loops,
            "static_score": static_score,
            "inputs": summarize_interface(reflection.get("inputs", [])),
            "outputs": summarize_interface(reflection.get("outputs", [])),
            "resources": summarize_resources(reflection),
            "glsl": f"glsl/{glsl_name}" if glsl_name else "",
            "assembly": f"spirv/{asm_name}",
            "reflection": f"reflection/{reflection_name}",
            "error": converted.stderr.strip() if converted.returncode else "",
        }

    indexed = list(enumerate(ordered_groups, 1))
    with concurrent.futures.ThreadPoolExecutor(max_workers=max(1, args.jobs)) as pool:
        rows = list(pool.map(analyze, indexed))
    rows.sort(key=lambda row: row["first"] if "first" in row else 1 << 60)

    fields = [
        "digest_fnv64", "representative_binary", "stage", "workgroup_size", "bytes", "capture_count",
        "first_capture", "last_capture", "texture_sample_ops", "image_read_ops",
        "image_write_ops", "arithmetic_ops", "conditional_branches", "loops",
        "rough_static_score", "inputs", "outputs",
        "resources", "glsl", "assembly", "reflection_json", "error",
    ]
    with (output / "inventory.csv").open("w", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=fields)
        writer.writeheader()
        for row in rows:
            capture_indices = [int(path.stem.split("-")[1]) for path in row["paths"]]
            writer.writerow({
                "digest_fnv64": row.get("digest", ""),
                "representative_binary": row["binary"].name,
                "stage": row.get("mode", "error"),
                "workgroup_size": row.get("workgroup_size", ""),
                "bytes": row.get("bytes", row["binary"].stat().st_size),
                "capture_count": row.get("captures", len(row["paths"])),
                "first_capture": row.get("first", min(capture_indices)),
                "last_capture": row.get("last", max(capture_indices)),
                "texture_sample_ops": row.get("texture_samples", 0),
                "image_read_ops": row.get("image_reads", 0),
                "image_write_ops": row.get("image_writes", 0),
                "arithmetic_ops": row.get("arithmetic", 0),
                "conditional_branches": row.get("branches", 0),
                "loops": row.get("loops", 0),
                "rough_static_score": row.get("static_score", 0),
                "inputs": row.get("inputs", ""),
                "outputs": row.get("outputs", ""),
                "resources": row.get("resources", ""),
                "glsl": row.get("glsl", ""),
                "assembly": row.get("assembly", ""),
                "reflection_json": row.get("reflection", ""),
                "error": row.get("error", ""),
            })

    valid = [row for row in rows if "mode" in row]
    stages = collections.Counter(row["mode"] for row in valid)
    report = [
        "# Captured Vulkan shader inventory", "",
        f"- Captured module files: {len(captures)}",
        f"- Unique shader binaries: {len(valid)}",
        f"- GLSL decompilations: {sum(bool(row.get('glsl')) for row in valid)}",
        f"- Reflection JSON files: {sum(bool(row.get('reflection')) for row in valid)}",
        "- Shader stages: " + ", ".join(f"{name} {count}" for name, count in sorted(stages.items())),
        "",
        "`inventory.csv` links each unique SPIR-V file to decompiled GLSL, SPIR-V assembly, and reflection JSON. Reflection describes declared stage interfaces and bound resource slots; it does not contain the runtime values or actual images/buffers bound at a draw.",
        "",
        "`rough_static_score` is a sorting aid, not a GPU timing estimate. It weights image reads/samples, image writes, arithmetic, branches, and loops. Actual cost depends on invocation count, resolution, control flow, and pass frequency.",
        "",
    ]
    for mode, heading in (("comp", "Compute"), ("frag", "Fragment")):
        report += [f"## Highest static-cost {heading.lower()} candidates", "",
                   "| Binary | Captures | Workgroup | Image reads | Image writes | Arithmetic | Inputs → outputs | Resources |",
                   "|---|---:|---:|---:|---:|---:|---|---|"]
        candidates = sorted(
            (row for row in valid if row["mode"] == mode),
            key=lambda row: row["static_score"], reverse=True,
        )[:25]
        for row in candidates:
            report.append(
                f"| `{row['binary'].name}` | {row['captures']} | {row['workgroup_size']} | {row['image_reads']} | {row['image_writes']} | {row['arithmetic']} | {row['inputs'][:100]} → {row['outputs'][:80]} | {row['resources'][:140]} |"
            )
        report.append("")

    pipeline_logs = sorted(shader_dir.glob("pipeline-capture-*.jsonl"))
    pipeline_records = 0
    pipeline_stages: dict[tuple[str, str], list[str]] = {}
    for pipeline_log in pipeline_logs:
        run_id = pipeline_log.stem.removeprefix("pipeline-capture-")
        with pipeline_log.open() as stream:
            for line in stream:
                if not line.strip():
                    continue
                pipeline_records += 1
                record = json.loads(line)
                stages = record.get("stages", [])
                if record.get("stage"):
                    stages.append(record["stage"])
                pipeline_stages[(run_id, record.get("pipeline", ""))] = [
                    f"{stage.get('stage_name', 'unknown')}:{stage.get('module', {}).get('digest_fnv64', 'uncaptured')}"
                    for stage in stages
                ]

    usage_logs = sorted(shader_dir.glob("pipeline-usage-*.jsonl"))
    pipeline_usage: dict[tuple[str, str], dict[str, int]] = {}
    usage_batches = 0
    for usage_log in usage_logs:
        run_id = usage_log.stem.removeprefix("pipeline-usage-")
        with usage_log.open() as stream:
            for line in stream:
                if not line.strip():
                    continue
                usage_batches += 1
                record = json.loads(line)
                for entry in record.get("pipelines", []):
                    key = (run_id, entry.get("pipeline", ""))
                    totals = pipeline_usage.setdefault(key, collections.defaultdict(int))
                    for field in (
                        "draw_calls", "indexed_draw_calls", "dispatch_calls",
                        "command_buffer_submissions", "vertices", "indices", "workgroups",
                    ):
                        totals[field] += int(entry.get(field, 0))

    with (output / "pipeline-usage.csv").open("w", newline="") as stream:
        fields = [
            "run_id", "pipeline", "stages_and_shader_digests", "draw_calls",
            "indexed_draw_calls", "dispatch_calls", "command_buffer_submissions",
            "vertices", "indices", "workgroups",
        ]
        writer = csv.DictWriter(stream, fieldnames=fields)
        writer.writeheader()
        for (run_id, pipeline), totals in sorted(pipeline_usage.items()):
            writer.writerow({
                "run_id": run_id,
                "pipeline": pipeline,
                "stages_and_shader_digests": ";".join(pipeline_stages.get((run_id, pipeline), [])),
                **totals,
            })

    report += [
        f"Pipeline creation records present: {pipeline_records} across {len(pipeline_logs)} run log(s).",
        f"Pipeline usage batches present: {usage_batches} across {len(usage_logs)} run log(s).",
        "`pipeline-usage.csv` links submitted draw and dispatch counts to pipeline stages and shader digests when the paired logs are available. These are command counts, not GPU timings.",
        "",
    ]
    (output / "README.md").write_text("\n".join(report))
    print(f"Analyzed {len(captures)} captures / {len(valid)} unique binaries into {output}")
    return 0 if len(valid) == len(groups) else 1


if __name__ == "__main__":
    sys.exit(main())
