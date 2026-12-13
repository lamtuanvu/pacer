The `production-*.ts` files capture `src/session/{host,viewers,queries,masking}.ts`
from `8df5fe2eb^`. Only import paths are relocated; the lifecycle implementation
is unchanged. The remaining imports use the retained production TS modules.
`host.ts` invokes that captured host with Bun. `create.ts` uses the production
TS supervisor and a local TERM-ignoring shell agent that exits on a release file.
Refusal scenarios damage only saved evidence after readiness. Tests release the
agent and wait for the host's exit receipt, including on assertion failure.

The wrapper can also create a separate-group direct sibling before invoking the
unchanged captured host. Refusal tests keep either the original child record or
replace it with that sibling, then release both processes through the same file.
