

/** Built-in macOS sounds, played from /System/Library/Sounds/<Capitalized>.aiff. */
export const MACOS_SOUNDS = ["basso", "blow", "bottle", "frog", "funk", "glass", "hero", "morse", "ping", "pop", "purr", "sosumi", "submarine", "tink"] as const;

/** Every `notificationSound` value; keep identical to Rust `pacer_config::notifications::SOUNDS`. */
export const NOTIFICATION_SOUNDS = ["pacer", "default", "off", ...MACOS_SOUNDS] as const;
