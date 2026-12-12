import React from "react";
import ReactDOM from "react-dom/client";
// Global styles first so per-view stylesheets (imported by App and the views) can override them.
import "@astryxdesign/core/astryx.css";
import "./styles.css";
import "./astryx-bridge.css";
import { App } from "./App";
import { StoreProvider } from "./store";
import { markChrome } from "./window";
import { Theme } from "@astryxdesign/core/theme";
import { themes, defaultThemeSlug } from "./astryx-themes";
import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "@fontsource-variable/inter";
import "@fontsource-variable/manrope";
import "@fontsource-variable/dm-sans";
import "@fontsource-variable/ibm-plex-sans";
import "@fontsource-variable/space-grotesk";
import "@fontsource-variable/jetbrains-mono";

markChrome();

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <Theme theme={themes[defaultThemeSlug]}>
      <StoreProvider>
        <App />
      </StoreProvider>
    </Theme>
  </React.StrictMode>,
);
