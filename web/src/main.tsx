import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { watchDialogs } from "./escape";
import "./style.css";

const root = document.getElementById("root");
if (!root) throw new Error("index.html has no root");
watchDialogs(document);
createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
