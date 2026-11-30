import type { CliCase } from "../../cli";

/** Routing and limits refusals that need no service. */
export const cases: CliCase[] = [
  {
    name: "route-grant-refused",
    argv: ["route"],
    env: { PACER_WORK_GRANT: "pwg_x" },
    home: "basic",
    service: "none",
  },
  { name: "route-repo-flag", argv: ["route", "--repo"], home: "basic", service: "none" },
  { name: "route-explain-no-goal", argv: ["route", "--explain"], home: "basic", service: "none" },
  { name: "limits-usage", argv: ["limits", "nope"], home: "basic", service: "none" },
];
