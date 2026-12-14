import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { createMcpServer } from "../../../../src/mcp/server";
import { makeCtx } from "../../../../src/ctx";
const server = createMcpServer(() => makeCtx());
const [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
await server.connect(serverSide);
const client = new Client({ name: "c5-registry-oracle", version: "1" });
await client.connect(clientSide);
// Use the same protocol-contract projection as test/mcp-parity.test.ts;
// SDK-added default execution metadata is not part of the app tool definition.
console.log(JSON.stringify((await client.listTools()).tools.map(({name, description, inputSchema, outputSchema}) => ({name, description, inputSchema, ...(outputSchema ? {outputSchema} : {})}))));
await client.close();
await server.close();
