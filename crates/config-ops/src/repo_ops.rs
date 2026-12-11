//! Native `repo.remove` over the registry files in `pacer-repos`. A workflow area that holds a
//! repository registers a [`RepoHolds`] check; with none registered nothing is held.
#![allow(clippy::result_large_err)]
use pacer_foundation::{
    Ctx,
    api::{Code, CoreError, OpFuture},
};
use serde_json::Value;
use std::sync::{OnceLock, RwLock};

use crate::host_read_ops::{invalid, object, type_name};

/// Says why a repository may not be removed right now (a workflow still holds it).
/// **S6 must register a holder** (`set_repo_holds`) when the workflow area lands; until then
/// `repo.remove` never refuses on a hold.
pub trait RepoHolds: Send + Sync {
    fn hold(&self, ctx: &Ctx, key: &str) -> Option<String>;
}

static HOLDS: OnceLock<RwLock<Vec<Box<dyn RepoHolds>>>> = OnceLock::new();

/// Registers a repository hold check.
pub fn set_repo_holds(holds: Box<dyn RepoHolds>) {
    HOLDS
        .get_or_init(Default::default)
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .push(holds);
}

fn held(ctx: &Ctx, key: &str) -> Option<String> {
    HOLDS
        .get()?
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find_map(|holder| holder.hold(ctx, key))
}

fn unusable_registry(ctx: &Ctx) -> CoreError {
    let state = ctx.pacer_home.join("state");
    CoreError::new(
        Code::InvalidInput,
        format!(
            "Cannot use the repository registry files under {}",
            state.display()
        ),
    )
    .hint("Repair or move repos.json and repo-paths.json aside.")
}

/// `z.object({key: z.string().min(1)})` over `params ?? {}`; unknown keys are stripped.
fn parse_key(params: &Value) -> Result<&str, CoreError> {
    let value = match params {
        Value::Null => None,
        params => object(params)?.get("key"),
    };
    let Some(Value::String(text)) = value else {
        return Err(invalid(format!(
            "key: Invalid input: expected string, received {}",
            value.map_or("undefined", type_name)
        )));
    };
    if text.is_empty() {
        return Err(invalid(
            "key: Too small: expected string to have >=1 characters",
        ));
    }
    Ok(text)
}

pub fn repo_remove(ctx: &Ctx, params: Value) -> OpFuture<'_> {
    Box::pin(async move {
        let key = parse_key(&params)?;
        if pacer_repos::remove_needs_core(&ctx.pacer_home, key) {
            return Err(unusable_registry(ctx));
        }
        // The hold is asked under the `repos` lock, so a workflow cannot slip in between.
        pacer_repos::remove_repo_unless(ctx, key, || held(ctx, key))
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    struct HoldA;
    struct HoldB;
    impl RepoHolds for HoldB {
        fn hold(&self, _: &Ctx, key: &str) -> Option<String> {
            (key == "github.com/b/held").then(|| "second workflow holds this repository".to_owned())
        }
    }
    impl RepoHolds for HoldA {
        fn hold(&self, _: &Ctx, key: &str) -> Option<String> {
            (key == "github.com/a/held").then(|| "a workflow holds this repository".to_owned())
        }
    }

    #[tokio::test]
    async fn a_held_repository_is_a_conflict_and_the_registry_is_untouched() {
        set_repo_holds(Box::new(HoldA));
        set_repo_holds(Box::new(HoldB));
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx::with(
            dir.path().into(),
            dir.path().into(),
            Default::default(),
            1.0,
        );
        let error = repo_remove(&ctx, json!({"key": "github.com/a/held"}))
            .await
            .unwrap_err();
        assert_eq!(error.code, Code::Conflict);
        assert_eq!(error.message, "a workflow holds this repository");
        assert!(!dir.path().join("state").exists());
        let second = repo_remove(&ctx, json!({"key": "github.com/b/held"}))
            .await
            .unwrap_err();
        assert_eq!(second.code, Code::Conflict);
        assert_eq!(second.message, "second workflow holds this repository");
        assert!(!dir.path().join("state").exists());
        let free = repo_remove(&ctx, json!({"key": "github.com/a/free"}))
            .await
            .unwrap();
        assert_eq!(free, json!({"removed": true}));
    }

    #[test]
    fn params_follow_zod_4() {
        let message = |params| parse_key(&params).unwrap_err().message;
        assert_eq!(parse_key(&json!({"key": "k", "extra": 1})).unwrap(), "k");
        let missing = "key: Invalid input: expected string, received undefined";
        assert_eq!(message(json!(null)), missing);
        assert_eq!(message(json!({})), missing);
        assert_eq!(
            message(json!({"key": null})),
            "key: Invalid input: expected string, received null"
        );
        assert_eq!(
            message(json!({"key": ""})),
            "key: Too small: expected string to have >=1 characters"
        );
        assert_eq!(
            message(json!([])),
            "params: Invalid input: expected object, received array"
        );
    }
}
