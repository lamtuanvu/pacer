import { hrefFor, routes } from "../../router";
/** Where a build run is shown. */
export const runsHref = (id: string): string => hrefFor(routes.runs(id));
