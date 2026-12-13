import { sessionHost } from "./production-host";
process.exit(await sessionHost(process.argv.at(-1)!));
