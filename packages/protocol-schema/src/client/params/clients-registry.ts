// Moved verbatim from src/clients/registry.ts (A1b). The src module re-exports these names.


export const CLIENT_KINDS = ["app", "desktop", "orca", "tui", "status", "tray", "cli"] as const;

export const NOTIFICATION_PERMISSIONS = ["not_determined", "denied", "authorized", "provisional", "ephemeral", "unsupported"] as const;

export const NOTIFICATION_ALERTS = ["none", "banner", "alert"] as const;
