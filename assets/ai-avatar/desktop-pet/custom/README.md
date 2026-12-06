# Custom Desktop Pets

Installed builds use
`<app_local_data_dir>/ai-avatar/models/desktop-pet/`. Place one unchanged Codex
hatch-pet v2 package in each child directory:

```text
pet-id/
  pet.json
  spritesheet.webp
```

The current scanner accepts exactly those two files. `pet.json` must reference
`spritesheet.webp`, declare `spriteVersionNumber: 2`, and use a safe stable ID.
The required atlas is 1536x2288 with 192x208 cells, 8 columns, 11 rows, nine
standard animation rows, and sixteen look directions.

Structural scanning checks the manifest and WebP container dimensions, not
pixel quality or animation semantics. Run the Codex hatch-pet v2 atlas validator
and visual QA before installation. The bundled hatch-pet skill available in the
current Codex environment is the locally verified package contract; no public
official Codex import/export manual has been independently verified for this
project.

For a new pet, ask Codex to use the installed `hatch-pet` skill with a character
reference or a concise visual description. Keep the generated `pet.json` and
`spritesheet.webp` together, review the contact sheet and all sixteen look
directions, then place the two-file package in the managed directory and press
Refresh in AI Avatar Settings. The public
[OpenAI skills repository](https://github.com/openai/skills/blob/main/skills/.curated/hatch-pet/SKILL.md)
and Codex community pet examples are useful workflow references, but they are
not treated as a stable YiChen import contract. This project follows the
versioned v2 contract bundled with the Codex environment used to create and
validate the asset.

Checked on 2026-07-30, the public repository page still describes the older
8x9, 1536x1872 package, while the installed v2 skill requires 8x11,
1536x2288, `spriteVersionNumber: 2`, and sixteen look directions. Do not place
an 8x9 package into YiChen unchanged: generate or convert it with the installed
v2 workflow first. This difference is why the public page is guidance rather
than the import authority.

Non-normative examples:

- [OpenAI Developer Community: custom Codex pets](https://community.openai.com/t/show-us-your-custom-codex-pet/1387591)
- [Mimi package and QA example](https://community.openai.com/t/mimi-a-custom-american-shorthair-pet-for-codex/1380295)
- [Create Your Own Codex Pet discussion](https://community.openai.com/t/create-your-own-codex-pet/1382044)

These pages are useful for packaging and QA ideas, but they are community
reports, not a versioned import specification. One current community report
also notes that the Pets screen has no visible package import/export control;
YiChen therefore keeps its own explicit managed-directory and Refresh flow.

The registered `codex-pet-v2` runtime resolves structurally valid packages
through the bounded managed-resource protocol and keeps the current package
resident only while desktop-pet mode owns the character window. The current
fixed action map translates YiChen cues only to standard Codex rows or bounded
host movements such as roaming, window climbing, grab, throw, and recovery. A
package cannot add scripts, paths, resources, commands, or a second animation
format.
