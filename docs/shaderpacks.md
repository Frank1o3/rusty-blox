# Shader packs

Shader packs are selected in Settings and are loaded on the next launch. The
client looks for ZIP files in:

```text
~/.local/share/rusty-blox/shaderpacks/opengl/
~/.local/share/rusty-blox/shaderpacks/vulkan/
```

With `XDG_DATA_HOME` set, replace `~/.local/share` with that directory. OpenGL
ES and Vulkan packs are separate because their source languages, shader
interfaces, and compiled formats can differ. The selected ZIP is read into
memory; it is not extracted. Use `shaderpack.json` at the ZIP root:

```json
{
  "format_version": 1,
  "name": "Example lighter shaders",
  "backend": "opengl",
  "replacements": [
    {
      "original": "64ec8ca65f837dc2",
      "stage": "fragment",
      "file": "shaders/64ec8ca65f837dc2.frag"
    }
  ]
}
```

Set `backend` to `opengl` or `vulkan`. Each `original` value is the 16-digit
FNV-1a digest in the captured filename. For OpenGL, use the GLSL source digest
from `gl-<stage>-<sequence>-<digest>.<stage>`. For Vulkan, use the SPIR-V
digest from `shader-<sequence>-<digest>.spv`. The replacement stage must be
`vertex`, `fragment`, `compute`, `geometry`, `tessellation_control`, or
`tessellation_evaluation` and must match the original shader. OpenGL replacement
files must be UTF-8 GLSL. Vulkan replacements must be SPIR-V binaries.

Create the ZIP so `shaderpack.json` is at its root, for example:

```sh
cd pack-directory
zip -r lighter-opengl.zip shaderpack.json shaders/
```

Then put `lighter-opengl.zip` in the OpenGL folder and select it in Settings.
The runtime replaces a shader only when its captured original digest and stage
match an entry. A mismatched or invalid pack is skipped with an error in the
runtime log. Vulkan SPIR-V is checked for its basic binary header and size;
full validation and pipeline compatibility remain the pack author's
responsibility. A replacement that fails pipeline creation can still cause
Roblox to reject that pipeline.

This first implementation swaps shader inputs as they are submitted during
startup. It does not rebuild already-created pipelines, so changing the pack
requires restarting Roblox. OpenGL shader replacement is source-based. Vulkan
replacement is module-based and must preserve the descriptor bindings, push
constants, stage interfaces, and other pipeline requirements of the original.

## OpenGL Combat Lite

`RustyBlox-OpenGL-CombatLite.zip` is generated from the user's captured OpenGL
GLSL in the data directory. It removes `PrefilteredEnvTexture` sampling from
captured material shaders (specular environment reflections), reduces the
captured EVSM and Beer shadow filters to their first center sample, reduces the
32-tap environment-map prefilter to one sample, and reduces the backdrop blur
to one sample. It keeps the original shader inputs, diffuse/albedo texture
sampling, and fragment outputs wherever possible, so scene geometry and base
surface textures remain visible while reflections and soft effects are reduced.

Select **Rusty Blox OpenGL Combat Lite** in Settings and choose the OpenGL
renderer, then restart Roblox. To regenerate it from the current captures, run:

```sh
python3 tools/build_opengl_combat_lite.py
```

The generated ZIP is written to
`~/.local/share/rusty-blox/shaderpacks/opengl/` (or the equivalent under
`$XDG_DATA_HOME`). The shader edits are static source-based optimizations; the
client must still be run in an experience to measure their frame-time impact.
