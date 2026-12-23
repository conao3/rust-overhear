/**
 * Apollo Client link and cache wiring.
 *
 * Routes subscriptions over `graphql-ws` WebSocket and queries/mutations over HTTP.
 * Normalizing `Segment` by `id` lets interim -> final ASR updates replace entries
 * seamlessly in place.
 */
import { ApolloClient, InMemoryCache, split } from "@apollo/client";
import { HttpLink } from "@apollo/client/link/http";
import { GraphQLWsLink } from "@apollo/client/link/subscriptions";
import { getMainDefinition } from "@apollo/client/utilities";
import { createClient } from "graphql-ws";

import { endpoint } from "./config";

const httpLink = new HttpLink({
  uri: endpoint.graphql,
  headers: endpoint.token ? { Authorization: `Bearer ${endpoint.token}` } : {},
});

const wsLink = new GraphQLWsLink(
  createClient({
    url: endpoint.websocket,
    // Pass the auth token via `connectionParams` because browser WebSockets cannot set custom headers.
    connectionParams: () => (endpoint.token ? { token: endpoint.token } : {}),
    retryAttempts: Infinity,
  }),
);

const link = split(
  ({ query }) => {
    const definition = getMainDefinition(query);
    return (
      definition.kind === "OperationDefinition" &&
      definition.operation === "subscription"
    );
  },
  wsLink,
  httpLink,
);

export const client = new ApolloClient({
  link,
  cache: new InMemoryCache({
    typePolicies: {
      Segment: { keyFields: ["id"] },
    },
  }),
});
