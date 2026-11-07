# Custom VRM Packages

Installed builds use `<app_local_data_dir>/ai-avatar/models/vrm3d/`. Place one
`*.vrm` file in each child directory and preserve its source or license notice.
The structural scanner accepts VRM 1.x metadata (`VRMC_vrm.meta`) and legacy
VRM 0.x metadata (`VRM.meta`), verifies the GLB 2 container, and rejects links
or files outside the managed directory.

Discovery reads only bounded metadata; it does not load or render the model.
The registered native runtime accepts structurally valid `vrm0`/`vrm1`
packages by managed model ID and performs a second, complete parse before
starting. A selectable package must provide the standard head/torso and both-arm
humanoid bones, valid skin influence for the driven bones, and an `aa` or `a`
mouth expression with morph bindings. Images must be embedded PNG or JPEG;
external image and buffer URIs are rejected. The hard file limit is 256 MiB.

The current fixed feature profile supports humanoid skinning, a fixed mouth
expression, and the `idle`, `wave`, `nod`, `think`, and `reply` actions. Optional
MToon, node-constraint, and spring-bone data are not simulated; a model that
marks an unsupported extension as required is rejected. Pointer tracking and
spring-bone switches remain disabled in AI Avatar Settings. CPU mode requires a
real DX12 CPU adapter and GPU mode requires a non-CPU DX12 adapter; neither mode
silently falls back to the other.
