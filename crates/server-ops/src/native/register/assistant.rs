use pacer_assistant_ops::assistant_ops;
use pacer_foundation::api::NativeOp;

pub(crate) fn ops() -> &'static [NativeOp] {
    &[
        NativeOp {
            name: "assistant.selftest",
            call: pacer_assistant_ops::selftest::assistant_selftest,
        },
        NativeOp {
            name: "assistant.status",
            call: assistant_ops::assistant_status,
        },
        NativeOp {
            name: "assistant.settings.get",
            call: assistant_ops::assistant_settings_get,
        },
        NativeOp {
            name: "assistant.settings.set",
            call: assistant_ops::assistant_settings_set,
        },
        NativeOp {
            name: "assistant.candidates",
            call: assistant_ops::assistant_candidates,
        },
        NativeOp {
            name: "assistant.ask",
            call: assistant_ops::turn::assistant_ask,
        },
        NativeOp {
            name: "assistant.cancel",
            call: assistant_ops::turn::assistant_cancel,
        },
        NativeOp {
            name: "assistant.summarise",
            call: assistant_ops::turn::assistant_summarise,
        },
        NativeOp {
            name: "assistant.conversations",
            call: assistant_ops::assistant_conversations,
        },
        NativeOp {
            name: "assistant.conversation",
            call: assistant_ops::assistant_conversation,
        },
        NativeOp {
            name: "assistant.turn",
            call: assistant_ops::assistant_turn,
        },
        NativeOp {
            name: "assistant.fork",
            call: assistant_ops::assistant_fork,
        },
        NativeOp {
            name: "assistant.delete",
            call: assistant_ops::assistant_delete,
        },
        NativeOp {
            name: "assistant.card.record",
            call: assistant_ops::assistant_card_record,
        },
        NativeOp {
            name: "assistant.card.refresh",
            call: assistant_ops::assistant_card_refresh,
        },
        NativeOp {
            name: "assistant.tool",
            call: assistant_ops::turn_tools::assistant_tool,
        },
    ]
}
