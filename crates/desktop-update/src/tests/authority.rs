#![allow(clippy::unwrap_used)]
use super::*;
use crate::record::tests::home;
use pacer_desktop_native::channel::Authority as _;
use pacer_desktop_native::peer::ProcessDetails;

struct AllowAll;
impl CodeIdentity for AllowAll {
    fn check_static(&self, _: &Path, _: Role) -> bool {
        true
    }
    fn check_process(&self, _: &ProcessDetails, _: Option<&[u32; 8]>, _: Role) -> bool {
        true
    }
}

fn process(pid: u32) -> ProcessIdentity {
    ProcessIdentity {
        pid,
        boot_id: "boot".into(),
        birth: "1".into(),
    }
}

fn authority(home: &Path) -> Arc<Authority> {
    Authority::new(Config {
        context: Context {
            home: home.to_path_buf(),
            pacer_home: home.to_path_buf(),
            port: Some("4317".into()),
            label: "label".into(),
        },
        service: process(1),
        executable: PathBuf::from("/nonexistent/pacer"),
        version: "1.0.0".into(),
        code: Arc::new(AllowAll),
        verify_service: Arc::new(|_| true),
        service_launch: None,
    })
}

fn channel_session(role: Role, connection: u64) -> channel::Session {
    channel::Session {
        connection,
        role,
        process: process(10),
        executable: PathBuf::from("/Applications/Fixture.app/Contents/MacOS/pacer"),
        session_id: "session-1".into(),
        client_id: "client-1".into(),
        installation: None,
    }
}

#[test]
fn an_unadmitted_desktop_gets_no_state_and_publishes_nothing() {
    let home = home();
    let authority = authority(home.path());
    authority.registered(&channel_session(Role::Desktop, 1));
    assert!(authority.sessions().is_empty());
    assert!(lock(&authority.connections).is_empty());
}

#[test]
fn a_helper_connection_is_tracked_until_it_closes() {
    let home = home();
    let authority = authority(home.path());
    authority.registered(&channel_session(Role::Helper, 2));
    assert_eq!(lock(&authority.connections).len(), 1);
    authority.closed(2);
    assert!(lock(&authority.connections).is_empty());
}

#[test]
fn an_unknown_session_cannot_be_reverified_or_authorised() {
    let home = home();
    let authority = authority(home.path());
    let session = Session {
        installation: pacer_desktop_native::adapter::Installation {
            id: "inst-1".into(),
            app_path: "/Applications/Fixture.app".into(),
            bundle_id: pacer_desktop_native::IDENTIFIERS.app.into(),
            owner_uid: 501,
            arch: pacer_desktop_native::adapter::Arch::Aarch64,
            pacer_home: "/tmp".into(),
            port: 4317,
            service_label: "label".into(),
            ownership: Ownership::Managed,
            version: "1.0.0".into(),
        },
        desktop_client_id: "client-1".into(),
        session_id: "session-1".into(),
        boot_id: "boot".into(),
        desktop: process(10),
        service: process(1),
    };
    assert!(authority.reverify(&session).is_err());
    let record = UpdateRecord::initial("inst-1");
    assert!(
        authority
            .verify_outcome(&session, &record, Outcome::Committed)
            .is_err()
    );
    assert!(
        authority
            .verify_outcome(&session, &record, Outcome::RecoveryFailed)
            .is_err()
    );
}
