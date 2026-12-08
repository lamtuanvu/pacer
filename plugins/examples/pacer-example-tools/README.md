# Plugin tools and commands

This unbundled example adds three MCP tools and two commands to pacer (plugin protocol 1.13.0).

| Contribution | What it does |
| --- | --- |
| tool `echo` | Returns the text, and who pacer says is calling |
| tools `read-file`, `write-file` | Use the calling task's folder through `fs.tree` |
| command `echo` | Prints its arguments, one per line |
| command `count` | Counts the lines of standard input |

Build and install it from this repository, after installing its dependencies. You need Bun on `PATH`.

```sh
bun run plugins/examples/pacer-example-tools/build.ts
home="${PACER_HOME:-$HOME/.pacer}/plugins/pacer-example-tools"
mkdir -p "$home/dist"
cp plugins/examples/pacer-example-tools/pacer-plugin.json "$home/"
cp plugins/examples/pacer-example-tools/dist/main.js "$home/dist/"
chmod +x "$home/dist/main.js"
pacer plugin enable pacer-example-tools
```

Run a command while the pacer service is running:

```sh
pacer x pacer-example-tools echo a b
```

Agents that pacer started with a work grant see the tools as `plugin__pacer-example-tools__echo` and so on. Your
planner sessions see them only after you allow it, in your own terminal:

```sh
pacer plugin tools pacer-example-tools on
```

pacer tells the plugin who is calling. Only an executor's call brings a folder, so `read-file` and `write-file` fail
for everyone else. They reach that task's folder and nothing else, never its `.git`.
