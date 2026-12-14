//! Re-read under the outbox lock, so a delayed publisher never appends older state.
use crate::{
    comments::{self, text},
    internal,
};
use pacer_foundation::{Ctx, api::CoreError};
use rusqlite::params;
use serde_json::json;
pub fn publish(ctx: &Ctx, ids: Option<&[String]>) -> Result<(), CoreError> {
    let ids = ids
        .map(serde_json::to_string)
        .transpose()
        .map_err(internal)?;
    let mut marked = Vec::new();
    let report = pacer_store::publish::publish_from(
        ctx,
        || {
            let mut run = || -> Result<Vec<serde_json::Value>, CoreError> {
                let db = comments::db(ctx)?;
                let due=db.prepare("SELECT t.id FROM canvas_threads t JOIN canvas_projects p ON p.id=t.project_id WHERE t.rev>t.published_rev AND p.token IS NOT NULL AND (?1 IS NULL OR t.id IN (SELECT value FROM json_each(?1))) ORDER BY t.rowid").map_err(internal)?.query_map([ids.as_deref()],|r|r.get::<_,String>(0)).map_err(internal)?.collect::<Result<Vec<_>,_>>().map_err(internal)?;
                let mut events = Vec::new();
                let mut held: Vec<(String, serde_json::Value)> = Vec::new();
                for id in due {
                    let t = comments::load(&db, &id)?;
                    if text(&t, "sentTo").starts_with("task:") {
                        for a in crate::attach::list(&db, text(&t, "projectId"))? {
                            if a["participant"] == t["sentTo"] {
                                let key = format!("{}/{}", text(&a, "projectId"), text(&a, "view"));
                                let event = json!({"type":"entity","data":{"kind":"canvas_attachment","id":key,"value":crate::attach::public(ctx,a)?}});
                                if let Some((_, prior)) = held.iter_mut().find(|(id, _)| id == &key)
                                {
                                    *prior = event;
                                } else {
                                    held.push((key, event));
                                }
                            }
                        }
                    }
                    let value = if let Some(mut seen) = comments::agent_thread(t.clone()) {
                        let omitted = t["comments"].as_array().map_or(0, Vec::len)
                            - seen["comments"].as_array().map_or(0, Vec::len);
                        if omitted > 0 {
                            seen["unsent"] = omitted.into();
                        }
                        seen
                    } else {
                        json!({"id":id,"projectId":t["projectId"],"state":t["state"],"delivery":t["delivery"],"rev":t["rev"]})
                    };
                    db.execute(
                        "UPDATE canvas_threads SET published_rev=? WHERE id=?",
                        params![t["rev"].as_i64(), id],
                    )
                    .map_err(internal)?;
                    marked.push(text(&t, "id").to_owned());
                    events.push(json!({"type":"entity","data":{"kind":"canvas_comment","id":id,"value":value}}));
                }
                events.extend(held.into_iter().map(|(_, event)| event));
                Ok(events)
            };
            run().map_err(|e| std::io::Error::other(e.message))
        },
        None,
        None,
    );
    if !report.errors.is_empty() {
        let db = comments::db(ctx)?;
        for id in marked {
            db.execute(
                "UPDATE canvas_threads SET published_rev=-1 WHERE id=?",
                [id],
            )
            .map_err(internal)?;
        }
        eprintln!("canvas comment publication: {}", report.errors.join("; "));
    }
    Ok(())
}
