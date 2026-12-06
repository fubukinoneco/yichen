import { createRoot } from "react-dom/client";
import { WorldRoom } from "./world-room.js";

const root = document.getElementById("root");
if (root !== null)
  createRoot(root).render(
    <WorldRoom personId="pixel-room-formal-spaces-v3" userDisplayName="房主" />,
  );
