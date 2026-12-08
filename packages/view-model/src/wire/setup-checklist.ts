import type { PolicySummary } from "../words";
export interface SetupItem { id:string; title:string; status:"done"|"pending"|"failed"; required:boolean; installed?:boolean; detail?:string; command?:string; action?:string; agent?:string; options?:string[] }

export interface SetupChecklist { policy?: PolicySummary; integration?: {configuration:"configured"|"unverified";invocation:"unverified"}; checkedAt:number; complete:boolean; /** Sticky first-run gate; once true it stays true even if probes regress. Absent on older services. */ onboarded?:boolean; ready:boolean; items:SetupItem[] }
