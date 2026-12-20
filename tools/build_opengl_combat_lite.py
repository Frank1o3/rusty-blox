#!/usr/bin/env python3
"""Build an aggressive OpenGL ES shader pack from captured Roblox GLSL."""

from __future__ import annotations

import argparse
import json
import re
import zipfile
from pathlib import Path


def shader_calls(source: str, sampler: str) -> list[tuple[int, int, str]]:
    """Return calls to texture* functions whose first argument is sampler."""
    found: list[tuple[int, int, str]] = []
    pattern = re.compile(r"\b(texture\w*)\s*\(")
    for match in pattern.finditer(source):
        start = match.start()
        opening = source.find("(", match.start())
        depth = 0
        commas: list[int] = []
        closing = None
        for index in range(opening, len(source)):
            char = source[index]
            if char == "(":
                depth += 1
            elif char == ")":
                depth -= 1
                if depth == 0:
                    closing = index
                    break
            elif char == "," and depth == 1:
                commas.append(index)
        if closing is None:
            continue
        first_arg = source[opening + 1 : commas[0] if commas else closing].strip()
        if first_arg == sampler:
            found.append((start, closing + 1, source[start : closing + 1]))
    return found


def replace_calls(source: str, calls: list[tuple[int, int, str]], replacement) -> str:
    for start, end, call in reversed(calls):
        source = source[:start] + replacement(call) + source[end:]
    return source


def collapse_to_center(source: str, calls: list[tuple[int, int, str]], sampler: str) -> str:
    """Replace a multi-tap kernel with one reusable center lookup."""
    if len(calls) < 2:
        return source
    first_start, _, center_call = calls[0]
    variable = "_rbx_center_" + re.sub(r"[^A-Za-z0-9_]", "_", sampler)
    source = replace_calls(source, calls, lambda _call: variable)
    statement_line = source.rfind("\n", 0, first_start) + 1
    declaration = f"    vec4 {variable} = {center_call};\n"
    return source[:statement_line] + declaration + source[statement_line:]


def fnv64(data: bytes) -> str:
    value = 0xCBF29CE484222325
    for byte in data:
        value = ((value ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return f"{value:016x}"


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--shader-dir",
        type=Path,
        default=Path.home() / ".local/share/rusty-blox/shaders",
    )
    parser.add_argument(
        "--output",
        type=Path,
        default=Path.home()
        / ".local/share/rusty-blox/shaderpacks/opengl/RustyBlox-OpenGL-CombatLite.zip",
    )
    args = parser.parse_args()

    shader_dir = args.shader_dir.expanduser().resolve()
    sources: dict[str, Path] = {}
    for path in sorted(shader_dir.glob("gl-fragment-*.frag")):
        source = path.read_bytes()
        digest = fnv64(source)
        if path.name.rsplit("-", 1)[-1].split(".")[0] != digest:
            raise SystemExit(f"capture digest mismatch: {path}")
        sources.setdefault(digest, path)

    replacements: list[dict[str, str]] = []
    shader_bytes: dict[str, bytes] = {}
    category_counts = {
        "reflections": 0,
        "envmap_prefilter": 0,
        "evsm_filter": 0,
        "beer_shadow": 0,
        "blur": 0,
    }

    for digest, path in sorted(sources.items()):
        original = path.read_text(encoding="utf-8", errors="strict")
        modified = original
        changed_categories: list[str] = []

        # Drop specular environment reflection samples but retain diffuse/albedo,
        # direct lighting, texture alpha, and the original fragment outputs.
        calls = shader_calls(modified, "PrefilteredEnvTexture")
        if calls:
            modified = replace_calls(modified, calls, lambda _call: "vec4(0.0)")
            changed_categories.append("reflections")

        # The captured cubemap prefilter uses a 32-direction convolution.
        # All taps are replaced by its central direction/LOD sample, which
        # avoids the large convolution without removing the cubemap itself.
        calls = shader_calls(modified, "envMapTexture")
        if len(calls) > 1:
            modified = collapse_to_center(modified, calls, "envMapTexture")
            changed_categories.append("envmap_prefilter")

        # EVSM and Beer shadow maps are sampled around a kernel. Reusing the
        # first (center) lookup collapses the blur to one tap while preserving
        # the shader's existing visibility math and output interface.
        for sampler, category in (
            ("EvsmTexture0Texture", "evsm_filter"),
            ("EvsmTexture1Texture", "evsm_filter"),
            ("BeerShadowMapTexture", "beer_shadow"),
        ):
            calls = shader_calls(modified, sampler)
            if len(calls) > 1:
                modified = collapse_to_center(modified, calls, sampler)
                if category not in changed_categories:
                    changed_categories.append(category)

        # Backdrop blur is purely cosmetic; keep its center source texel and
        # preserve the UI image while removing the 16 surrounding taps.
        calls = shader_calls(modified, "DiffuseMapTexture")
        if "BackdropGaussianKernelCB" in modified and len(calls) > 1:
            modified = collapse_to_center(modified, calls, "DiffuseMapTexture")
            changed_categories.append("blur")

        if not changed_categories or modified == original:
            continue
        output_name = f"shaders/{digest}.frag"
        shader_bytes[output_name] = modified.encode("utf-8")
        replacements.append({"original": digest, "stage": "fragment", "file": output_name})
        for category in changed_categories:
            category_counts[category] += 1

    manifest = {
        "format_version": 1,
        "name": "Rusty Blox OpenGL Combat Lite",
        "backend": "opengl",
        "description": (
            "Performance focused: removes captured specular environment reflections, "
            "reduces cubemap prefiltering to one sample, "
            "reduces EVSM and Beer shadow filters to one center tap, and disables "
            "backdrop blur. Diffuse textures and scene geometry remain intact."
        ),
        "replacements": replacements,
    }
    targeted_samplers = (
        "PrefilteredEnvTexture",
        "envMapTexture",
        "EvsmTexture0Texture",
        "EvsmTexture1Texture",
        "BeerShadowMapTexture",
    )
    before_samples = after_samples = 0
    for replacement in replacements:
        original = sources[replacement["original"]].read_text(encoding="utf-8")
        modified = shader_bytes[replacement["file"]].decode("utf-8")
        samplers = targeted_samplers + (
            ("DiffuseMapTexture",) if "BackdropGaussianKernelCB" in original else ()
        )
        before_samples += sum(len(shader_calls(original, sampler)) for sampler in samplers)
        after_samples += sum(len(shader_calls(modified, sampler)) for sampler in samplers)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(args.output, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        archive.writestr("shaderpack.json", json.dumps(manifest, indent=2) + "\n")
        for name, contents in sorted(shader_bytes.items()):
            archive.writestr(name, contents)

    print(f"Unique captured fragment shaders: {len(sources)}")
    print(f"Pack replacements: {len(replacements)}")
    print(f"Affected shader modules by category: {category_counts}")
    print(f"Targeted texture calls in packed modules before/after: {before_samples}/{after_samples}")
    print(f"Wrote {args.output} ({args.output.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
