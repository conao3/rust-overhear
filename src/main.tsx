/** Entry point for Studio (history, vocabulary, settings); see `caption.tsx` for the overlay bar. */
import { ApolloProvider } from "@apollo/client/react";
import React from "react";
import ReactDOM from "react-dom/client";

import { App } from "./App";
import { client } from "./lib/apollo";
import "./index.css";
import { RubyProvider } from "./lib/ruby";

const root = document.getElementById("root");
if (!root) throw new Error("#root is missing");

ReactDOM.createRoot(root).render(
  <React.StrictMode>
    <ApolloProvider client={client}>
      <RubyProvider>
        <App />
      </RubyProvider>
    </ApolloProvider>
  </React.StrictMode>,
);
