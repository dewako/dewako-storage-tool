import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";

// Hide the web view's own right-click menu. Text boxes keep it for copy and paste,
// and the Partitions screen shows its own menu.
window.addEventListener("contextmenu", (e) => {
  if (!(e.target as HTMLElement).closest("input[type=text], input[type=number], textarea")) e.preventDefault();
});

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);
