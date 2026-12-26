import { createRoot } from "react-dom/client";
import { DesktopDashboard } from "./desktop.js";

const root = document.querySelector("#app");
if (root === null) throw new Error("Dashboard root is missing");
createRoot(root).render(<DesktopDashboard />);
