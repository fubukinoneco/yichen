# Custom Live2D Packages

Installed builds use
`<app_local_data_dir>/ai-avatar/models/live2d/`. Place one complete Cubism
Model 3 package in each child directory. The package must contain exactly one
`*.model3.json` entry; every referenced MOC, texture, motion, expression,
physics, pose, user-data, and display-info file must remain inside that child
directory.

The application rejects absolute paths, parent traversal, scripts, network
URLs, and packages whose Cubism runtime or publishing license is incompatible
with the installed YiChen build. The scanner performs structural validation,
then the registered `live2d-cubism3` runtime resolves the entry through the
bounded `yichen-avatar` protocol. A valid package can be selected in the current
GPU Live2D runtime; arbitrary package actions are not enabled, and CPU Live2D
remains blocked pending the native renderer.

Allowing end users to add arbitrary Live2D models is likely to make YiChen an
Expandable Application. Public release remains gated by Live2D review and the
applicable Publication License Agreement:
<https://www.live2d.com/en/sdk/license/expandable/>.
