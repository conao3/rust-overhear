/**
 * Entry point for the caption overlay window.
 *
 * Uses a dedicated HTML page (`caption.html`) separate from Studio because query-string
 * routing such as `?window=caption` works under Vite dev server but breaks packaged
 * static asset path resolution.
 */
import { ApolloProvider } from "@apollo/client/react";
import React from "react";
import ReactDOM from "react-dom/client";

import { CaptionWindow } from "./CaptionWindow";
import { client } from "./lib/apollo";
import "./index.css";
import { RubyProvider } from "./lib/ruby";

const root = document.getElementById("root");
if (!root) throw new Error("#root is missing");

ReactDOM.createRoot(root).render(
  <React.StrictMode>
    <ApolloProvider client={client}>
      <RubyProvider>
        <CaptionWindow />
      </RubyProvider>
    </ApolloProvider>
  </React.StrictMode>,
);
