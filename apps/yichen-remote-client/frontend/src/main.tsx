import { createRoot } from "react-dom/client";
import { ClientApp } from "./shell.js";
import "./styles.css";

createRoot(document.getElementById("root")!).render(<ClientApp />);
