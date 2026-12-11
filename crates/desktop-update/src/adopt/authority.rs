//! Adoption operations of the verified native authority (`native-provider.ts`).
use super::*;
use crate::adopt::{native, store};
impl Authority {
    pub(super) fn recovery_adoption(
        &self,
        id: &str,
        desktop: &ProcessIdentity,
    ) -> Result<native::Transaction, CoreError> {
        let record = store::read(self.pacer_home(), id)?.ok_or_else(denied)?;
        if !record.pending()
            || record.authority.boot_id == desktop.boot_id
            || desktop.boot_id != self.config.service.boot_id
        {
            return Err(denied());
        }
        let tx = native::read(self.pacer_home(), id, &record.transaction_id, false)?;
        if tx.authorization.is_none() || !self.has_reservation(&record.transaction_id) {
            return Err(denied());
        }
        Ok(tx)
    }

    pub(super) fn inspect_adoption_authority(
        &self,
        s: &Session,
    ) -> Result<store::Authority, CoreError> {
        let id = self.connection_of(s).ok_or_else(denied)?;
        let connections = lock(&self.connections);
        let c = connections.get(&id).ok_or_else(denied)?;
        if s.installation.ownership != Ownership::Attached
            || c.adoption.is_some()
            || c.ticket.is_some()
            || c.recovery_installation_id.is_some()
        {
            return Err(denied());
        }
        let source = store::Authority {
            target: s.installation.clone(),
            native_session_id: s.session_id.clone(),
            desktop_client_id: s.desktop_client_id.clone(),
            boot_id: s.boot_id.clone(),
            desktop: s.desktop.clone(),
            service: s.service.clone(),
            service_version: self.config.version.clone(),
            old_service_executable: self.config.executable.to_string_lossy().into_owned(),
            new_service_executable: Path::new(&s.installation.app_path)
                .join(installation::BUNDLED_CLI_PATH)
                .to_string_lossy()
                .into_owned(),
        };
        if !source.valid() {
            return Err(denied());
        }
        Ok(source)
    }
    pub(super) fn grant_adoption(
        &self,
        s: &Session,
        record: &store::Record,
        p: &Prepared,
    ) -> Result<bool, CoreError> {
        self.reverify(s)?;
        self.verify_service(true)?;
        let b = &p.frame.binding;
        let txid = b.transaction_id.as_deref().ok_or_else(denied)?;
        if p.reservation_id != txid || !self.has_reservation(txid) {
            return Err(denied());
        }
        let tx = native::read(self.pacer_home(), &b.installation_id, txid, false)?;
        if tx.binding != *b
            || tx.digest != p.journal_sha256
            || tx.record != *record
            || self.inspect_adoption_authority(s)? != *tx.source()
        {
            return Err(denied());
        }
        native::grant(&tx)?;
        Ok(true)
    }
    pub(super) fn adoption_outcome(
        &self,
        record: &store::Record,
        outcome: Outcome,
    ) -> Result<(Installation, bool), CoreError> {
        let tx = native::read(
            self.pacer_home(),
            &record.installation_id,
            &record.transaction_id,
            true,
        )?;
        let expected = match outcome {
            Outcome::Committed => "committed",
            Outcome::Restored => "restored",
            _ => return Err(denied()),
        };
        if tx.state() != expected {
            return Err(denied());
        }
        if tx.authorization.is_none() {
            self.verify_bundle(Path::new(&tx.source().target.app_path))?;
            installation::verify(&self.config.context, &tx.source().target)?;
            return Ok((tx.source().target.clone(), false));
        }
        let proof = tx.proof().ok_or_else(denied)?;
        let (id, session, installation) = {
            let cs = lock(&self.connections);
            let (id, c) = cs
                .iter()
                .find(|(_, c)| c.ready && c.adoption_proof.as_ref() == Some(proof))
                .ok_or_else(denied)?;
            (
                *id,
                c.published.clone().ok_or_else(denied)?,
                c.installation.clone().ok_or_else(denied)?,
            )
        };
        self.reverify(&session)?;
        let expected_id = if outcome == Outcome::Committed {
            tx.manifest["expectedNewInstallationId"]
                .as_str()
                .ok_or_else(denied)?
        } else {
            &tx.source().target.id
        };
        if installation.id != expected_id {
            return Err(denied());
        }
        let mut cs = lock(&self.connections);
        let c = cs.get_mut(&id).ok_or_else(denied)?;
        c.adoption = None;
        c.recovery_installation_id = None;
        c.maintenance = None;
        c.published = None;
        self.publish(c)?;
        Ok((installation, true))
    }
    pub(super) fn adoption_ready(&self, id: u64, request: &Request) -> Result<Value, CoreError> {
        let (plan, process, session_id, installation) = {
            let cs = lock(&self.connections);
            let c = cs.get(&id).ok_or_else(denied)?;
            (
                c.adoption.clone().ok_or_else(denied)?,
                c.process.clone(),
                c.session_id.clone(),
                c.installation.clone().ok_or_else(denied)?,
            )
        };
        let (_, selected) = native::verify_launch(
            self.pacer_home(),
            &plan,
            &process,
            &self.config.service,
            &self.config.executable,
            &self.config.version,
        )?;
        let proof = json!({"installationId":plan["installationId"],"transactionId":plan["transactionId"],"resultingInstallationId":selected["installationId"],"branch":selected["branch"],"desktop":process,"nativeSessionId":session_id,"desktopVersion":installation.version,"service":self.config.service,"serviceVersion":self.config.version,"protocol":3,"desktopSignedIn":true,"validStateRead":true});
        if request.body.get("proof").is_some_and(|p| !p.is_null())
            || request.body.get("adoptionProof") != Some(&proof)
            || !native::readiness(&proof)
        {
            return Err(denied());
        }
        let mut cs = lock(&self.connections);
        let c = cs.get_mut(&id).ok_or_else(denied)?;
        self.publish(c)?;
        c.adoption_proof = Some(proof);
        c.ready = true;
        Ok(json!({"schema":1,"kind":"ready","sequence":request.sequence}))
    }
    pub(super) fn adoption_request(
        &self,
        r: &Request,
        channel: &Channel,
    ) -> Result<Reply, CoreError> {
        let b = r.binding.as_ref().ok_or_else(denied)?;
        let txid = b.transaction_id.as_deref().ok_or_else(denied)?;
        if r.kind == "adoption-context" {
            let prepared = self
                .pacer_home()
                .join("desktop-updates/native")
                .join(&b.installation_id)
                .join(txid)
                .join("adoption-prepared.json");
            let tx = if prepared.exists() {
                Some(
                    native::read(self.pacer_home(), &b.installation_id, txid, false).or_else(
                        |_| native::read(self.pacer_home(), &b.installation_id, txid, true),
                    )?,
                )
            } else {
                None
            };
            let record = match &tx {
                Some(tx) => tx.record.clone(),
                None => store::read(self.pacer_home(), &b.installation_id)?.ok_or_else(denied)?,
            };
            if record.transaction_id != txid || b.revision > record.revision {
                return Err(denied());
            }
            if tx
                .as_ref()
                .is_none_or(|t| !matches!(t.state(), "committed" | "restored"))
                && !self.has_reservation(txid)
            {
                return Err(denied());
            }
            if tx.is_none() {
                let live = self
                    .sessions()
                    .into_iter()
                    .find(|s| s.session_id == record.authority.native_session_id)
                    .ok_or_else(denied)?;
                if record.phase != "reserved" || b.revision != record.revision {
                    return Err(denied());
                }
                self.reverify(&live)?;
            }
            let receipt = record
                .receipts
                .iter()
                .find(|r| r.action == "adopt" && r.transaction_id == txid)
                .ok_or_else(denied)?;
            return Ok(Reply::Frame(
                json!({"schema":1,"binding":b,"transactionKind":"adoption","source":record.authority,"service":self.config.service,"serviceExecutable":self.config.executable,"serviceVersion":self.config.version,"protocol":3,"admissionProtocol":1,"stateCompatible":true,"request":{"requestId":receipt.request_id,"fingerprint":receipt.fingerprint},"transaction":{"reservationId":txid,"journalSha256":tx.as_ref().map(|tx|&tx.digest),"authorized":tx.as_ref().is_some_and(|tx|tx.authorization.is_some())}}),
            ));
        }
        let tx = native::read(
            self.pacer_home(),
            &b.installation_id,
            txid,
            r.kind == "adoption-release",
        )?;
        if b.revision > tx.record.revision {
            return Err(denied());
        }
        if r.kind == "adoption-recovery-context" {
            if tx.authorization.is_none()
                || !self.has_reservation(txid)
                || tx.source().boot_id == self.config.service.boot_id
                || Path::new(&tx.source().old_service_executable) != self.config.executable
                || tx.source().service_version != self.config.version
            {
                return Err(denied());
            }
            let cs = lock(&self.connections);
            let peers: Vec<_> = cs
                .values()
                .filter(|c| {
                    c.ready
                        && c.role == Role::Desktop
                        && c.installation.as_ref().is_some_and(|i| {
                            i.app_path == tx.source().target.app_path
                                && i.version == tx.source().target.version
                        })
                        && c.process.boot_id == self.config.service.boot_id
                })
                .collect();
            if peers.len() > 1 {
                return Err(denied());
            }
            let result = if let Some(c) = peers.first() {
                self.verify_desktop(&c.process)?;
                json!({"desktop":c.process,"nativeSessionId":c.session_id,"service":self.config.service,"serviceExecutable":self.config.executable,"serviceVersion":self.config.version,"protocol":3})
            } else {
                Value::Null
            };
            return Ok(Reply::Frame(result));
        }
        self.verify_service(true)?;
        if r.kind != "adoption-release"
            && (tx.authorization.is_none() || !self.has_reservation(txid))
        {
            return Err(denied());
        }
        let plan = native::reconnect(&tx);
        match r.kind.as_str() {
            "adoption-reconnect" => {
                if r.body["plan"] != plan {
                    return Err(denied());
                }
                let id = lock(&self.connections)
                    .iter()
                    .find(|(_, c)| {
                        c.session_id == plan["nativeSessionId"]
                            && json!(c.process) == plan["desktop"]
                    })
                    .map(|(id, _)| *id)
                    .ok_or_else(denied)?;
                self.adoption_effect(channel, id, "adoption-reconnect", None, Some(&plan))?;
                self.set_maintenance(id, Some(txid.into()));
            }
            "adoption-observe-launch" => {
                let selected = tx.steps().iter().rev().find(|s| {
                    s["action"]["kind"] == "launch-service"
                        && s["action"]["branch"] == r.body["branch"]
                        && s["intentBootId"] == self.config.service.boot_id
                });
                let managed = r.body["branch"] == "managed";
                let executable = if managed {
                    &tx.source().new_service_executable
                } else {
                    &tx.source().old_service_executable
                };
                let version = if managed {
                    &tx.source().target.version
                } else {
                    &tx.source().service_version
                };
                let Some(s) = selected.filter(|_| {
                    Path::new(executable) == self.config.executable
                        && *version == self.config.version
                }) else {
                    return Ok(Reply::Frame(Value::Null));
                };
                if !s["evidence"].is_null()
                    && (s["evidence"]["kind"] != "launched"
                        || s["evidence"]["launch"]["process"] != json!(self.config.service))
                {
                    return Err(denied());
                }
                return Ok(Reply::Frame(
                    json!({"role":"service","release":if managed{"candidate"}else{"old"},"launchId":s["action"]["launchId"],"process":self.config.service,"nativeSessionId":s["action"]["launchId"],"version":version}),
                ));
            }
            "adoption-readiness" => {
                let found = lock(&self.connections)
                    .values()
                    .filter(|c| c.ready)
                    .filter_map(|c| c.adoption_proof.as_ref())
                    .find(|p| {
                        p["installationId"] == b.installation_id
                            && p["transactionId"] == txid
                            && p["branch"] == r.body["branch"]
                    })
                    .cloned();
                return Ok(Reply::Frame(found.unwrap_or(Value::Null)));
            }
            "adoption-suppress" => {
                if !lock(&self.connections).values().any(|c| {
                    json!(c.process) == plan["desktop"] && c.maintenance.as_deref() == Some(txid)
                }) {
                    return Err(denied());
                }
            }
            "adoption-shutdown" => {
                if r.body["expected"] != json!(self.config.service) {
                    return Err(denied());
                }
                if self.config.service != tx.source().service {
                    let desktop: ProcessIdentity =
                        serde_json::from_value(plan["desktop"].clone()).map_err(|_| denied())?;
                    native::verify_launch(
                        self.pacer_home(),
                        &plan,
                        &desktop,
                        &self.config.service,
                        &self.config.executable,
                        &self.config.version,
                    )?;
                }
                return Ok(Reply::FrameThenShutdown(ack(r)));
            }
            "adoption-release" => {
                if tx.authorization.is_some() {
                    let proof = tx.proof().ok_or_else(denied)?;
                    let desktop = lock(&self.connections)
                        .iter()
                        .find(|(_, c)| c.ready && c.adoption_proof.as_ref() == Some(proof))
                        .map(|(id, c)| (*id, c.installation.clone()));
                    if self.has_reservation(txid) && desktop.is_none() {
                        return Err(denied());
                    }
                    if let Some((id, installation)) = desktop {
                        let mut binding = b.clone();
                        binding.installation_id = installation.ok_or_else(denied)?.id;
                        self.adoption_effect(channel, id, "resume", Some(&binding), None)?;
                        self.set_maintenance(id, None);
                    }
                } else {
                    self.verify_bundle(Path::new(&tx.source().target.app_path))?;
                    installation::verify(&self.config.context, &tx.source().target)?;
                }
                self.release_reservation(txid)?;
            }
            _ => return Err(denied()),
        }
        Ok(Reply::Frame(ack(r)))
    }
}
