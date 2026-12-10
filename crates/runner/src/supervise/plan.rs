//! The recovery decision (R45, design §3.5 "Recovery by gap"): what to do with a running task
//! whose attempt this process does not track, from what is on disk and in the process table.
//! A pure function of [`Facts`], so every row of the table is a unit test.

/// What recovery found for one attempt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    /// A wrapper process for this run directory is alive (process scan, not only the `pid` file).
    pub wrapper_alive: bool,
    /// The `exit` receipt, when the wrapper wrote one.
    pub exit: Option<i32>,
    /// `child` was written: the agent group existed (and the gate may have opened).
    pub has_child: bool,
    /// `started` was written: the driver handshake finished.
    pub started: bool,
    /// A process of the agent's group is still alive.
    pub group_alive: bool,
    /// The journal holds a line written to the agent: it was given work.
    pub turn_sent: bool,
    /// `_attempt-exec` left its "gate closed" marker: the agent did not run.
    pub gate_closed: bool,
    /// This attempt was already relaunched once.
    pub relaunched: bool,
    /// A stop request is on the record.
    pub stop_pending: bool,
    /// The stop request is older than its 600 s deadline (R46).
    pub stop_expired: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Plan {
    /// A live wrapper: connect to it and fold its journal again.
    Attach,
    /// The receipt is written: settle from it and the journal.
    Finish,
    /// The wrapper is gone with no receipt, and an agent ran: R44 `lost` (exit 137), after the
    /// agent group is stopped under R46's guard.
    Lost,
    /// A stop ran past its deadline without a confirmed end: settle `stopped` unverified.
    Unverified,
    /// No agent ran: start the same attempt again once.
    Relaunch,
    /// No agent ran and a relaunch was already used, or the group had to be killed: back to the
    /// queue.
    Requeue,
    /// No agent ran and a stop is pending: `stopped`, with no executor.
    StoppedBeforeRun,
}

pub(crate) fn decide(f: &Facts) -> Plan {
    if f.wrapper_alive {
        return if f.stop_expired && f.exit.is_none() {
            Plan::Unverified
        } else {
            Plan::Attach
        };
    }
    if f.exit.is_some() {
        return Plan::Finish;
    }
    // `started` is written only after the gate opened and the handshake finished, so it wins
    // over any gate marker. Otherwise the marker proves no agent ran.
    let agent_ran = f.started || (!f.gate_closed && f.has_child && f.turn_sent);
    if agent_ran {
        return if f.stop_expired && f.group_alive {
            Plan::Unverified
        } else {
            Plan::Lost
        };
    }
    if f.stop_pending {
        return Plan::StoppedBeforeRun;
    }
    if f.group_alive || f.relaunched {
        return Plan::Requeue;
    }
    Plan::Relaunch
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        Facts::default()
    }

    #[test]
    fn a_live_wrapper_is_attached_to_whatever_else_is_on_disk() {
        let f = Facts {
            wrapper_alive: true,
            exit: Some(0),
            started: true,
            ..facts()
        };
        assert_eq!(decide(&f), Plan::Attach);
    }

    #[test]
    fn a_receipt_finishes_the_attempt() {
        let f = Facts {
            exit: Some(143),
            started: true,
            ..facts()
        };
        assert_eq!(decide(&f), Plan::Finish);
    }

    #[test]
    fn crash_after_reserve_or_after_the_dir_relaunches_once_then_requeues() {
        assert_eq!(decide(&facts()), Plan::Relaunch);
        let again = Facts {
            relaunched: true,
            ..facts()
        };
        assert_eq!(decide(&again), Plan::Requeue);
    }

    #[test]
    fn a_wrapper_killed_before_the_gate_relaunches() {
        // X3: `child` was written, the gate never opened, the agent never ran.
        let f = Facts {
            has_child: true,
            gate_closed: true,
            ..facts()
        };
        assert_eq!(decide(&f), Plan::Relaunch);
        // Even with a journal line to the agent: the marker is the proof.
        let f = Facts {
            turn_sent: true,
            ..f
        };
        assert_eq!(decide(&f), Plan::Relaunch);
    }

    #[test]
    fn a_started_attempt_is_never_relaunched_whatever_its_stderr_says() {
        // N3: an agent that ran may have printed the gate text itself.
        let f = Facts {
            has_child: true,
            started: true,
            gate_closed: true,
            ..facts()
        };
        assert_eq!(decide(&f), Plan::Lost);
    }

    #[test]
    fn an_agent_group_without_a_wrapper_is_killed_and_requeued_before_the_handshake() {
        let f = Facts {
            has_child: true,
            group_alive: true,
            ..facts()
        };
        assert_eq!(decide(&f), Plan::Requeue);
    }

    #[test]
    fn started_without_a_wrapper_or_receipt_is_lost() {
        let f = Facts {
            started: true,
            ..facts()
        };
        assert_eq!(decide(&f), Plan::Lost);
        let alive = Facts {
            group_alive: true,
            ..f.clone()
        };
        assert_eq!(decide(&alive), Plan::Lost);
        let given_work = Facts {
            has_child: true,
            turn_sent: true,
            ..facts()
        };
        assert_eq!(decide(&given_work), Plan::Lost);
    }

    #[test]
    fn a_stop_with_no_agent_run_is_stopped_before_it_ran() {
        let f = Facts {
            stop_pending: true,
            ..facts()
        };
        assert_eq!(decide(&f), Plan::StoppedBeforeRun);
    }

    #[test]
    fn an_expired_stop_settles_unverified_instead_of_waiting_forever() {
        let alive = Facts {
            wrapper_alive: true,
            stop_pending: true,
            stop_expired: true,
            ..facts()
        };
        assert_eq!(decide(&alive), Plan::Unverified);
        let stuck_group = Facts {
            started: true,
            group_alive: true,
            stop_pending: true,
            stop_expired: true,
            ..facts()
        };
        assert_eq!(decide(&stuck_group), Plan::Unverified);
        let fresh = Facts {
            stop_expired: false,
            ..stuck_group
        };
        assert_eq!(decide(&fresh), Plan::Lost);
    }
}
