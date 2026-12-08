/** The operations that call plugin tools and commands. Only the running service answers them: it holds the one plugin host. */
export const PLUGIN_CALL_OPS: readonly string[] = ["plugin.tool.list", "plugin.tool.call", "plugin.command.run"];
/** Those that wait for the plugin. They run up to the protocol's 60 s deadline, so a client waits longer than that. */
export const PLUGIN_RUN_OPS: readonly string[] = ["plugin.tool.call", "plugin.command.run"];
export const PLUGIN_RUN_TIMEOUT_MS = 75_000;
