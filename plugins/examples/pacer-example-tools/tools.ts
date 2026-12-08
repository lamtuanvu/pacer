import { commandRun, mcpToolCall, PluginError, type HostClient } from '@pacer/plugin';

const text = (value: string, isError = false) => ({ content: [{ type: 'text' as const, text: value }], isError });

/** The folder of the task that called. Only an executor's call has one. */
async function folder(host: HostClient): Promise<string> {
  const [root] = await host.trees!.roots();
  if (!root) throw new PluginError('capability_denied', 'no directory was granted to this call');
  return root.tree;
}

export const toolHandlers = {
  ...mcpToolCall(async ({ name, input, caller }, _signal, host) => {
    const { text: value = '', path = '' } = input as { text?: string; path?: string };
    if (name === 'echo') return text(`${caller.kind}: ${value}`);
    try {
      const tree = await folder(host);
      if (name === 'read-file') return text(Buffer.from(await host.trees!.read(tree, path)).toString('utf8'));
      await host.trees!.write(tree, path, Buffer.from(value, 'utf8'));
      return text(`wrote ${path}`);
    } catch (error) {
      return text(error instanceof Error ? error.message : String(error), true);
    }
  }),
  ...commandRun(async ({ name, argv, stdin }) => {
    if (name === 'echo') return { stdout: argv.map(argument => `${argument}\n`).join(''), stderr: '', exitCode: 0 };
    if (stdin === undefined) return { stdout: '', stderr: 'count: no standard input\n', exitCode: 2 };
    return { stdout: `${stdin.split('\n').filter(Boolean).length}\n`, stderr: '', exitCode: 0 };
  }),
};
