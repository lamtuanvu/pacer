// Moved verbatim from src/core/config.ts (A1b). The src module re-exports these names.


export const CONFIG_KEYS = ['execution.auto_clean','task_retention_days','execution.local_max_tasks','execution.local_memory_pressure_limit','execution.local_load_limit','execution.launch_mode','execution.backend','planner','pacing.order','pacing.policy','pacing.planner_reserve','pacing.planner_reserve_headroom','pacing.planner_probe','pacing.accounts','pacing.fill_threshold','pacing.balance','pacing.planner_tier_fallback','update_check','update_channel','terminal.app','terminal.open'] as const;
