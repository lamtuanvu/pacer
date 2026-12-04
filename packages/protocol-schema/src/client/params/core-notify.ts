// Moved verbatim from src/core/notify.ts (A1b). The src module re-exports these names.


export const MACOS_SOUNDS = ["basso", "blow", "bottle", "frog", "funk", "glass", "hero", "morse", "ping", "pop", "purr", "sosumi", "submarine", "tink"] as const;

export const NOTIFICATION_SOUNDS = ["pacer", "default", "off", ...MACOS_SOUNDS] as const;
