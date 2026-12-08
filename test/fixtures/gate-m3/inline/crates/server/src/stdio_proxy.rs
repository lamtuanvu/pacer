//! Fixture: stdio door; requests the negated chain does not keep fall through to the Core child.
async fn forward_input(mut core: W, ctx: &Ctx, registry: &Registry<'_>) -> io::Result<()> {
    let mut line = Vec::new();
    loop {
        let request = read(&mut line).await?;
        if let Some(op) = registry.get(&request.method) {
            let params = request.params.clone();
            if !(op.name == "config.set"
                && crate::native::config_set_stays_forwarded(&ctx.at_now(), &params))
                && !crate::native::area_stays_forwarded(&ctx.at_now(), op.name, &params)
            {
                if crate::native::session_ops::uses_admission(op.name) {
                    use crate::native::session_ops::{Admission, admit};
                    let result = match admit(ctx, op.name, &params) {
                        Ok(Admission::Core) => {
                            core.write_all(&line).await?;
                            continue;
                        }
                        Ok(Admission::Native(reply)) => Ok(reply),
                        Err(error) => Err(error),
                    };
                    write_reply(result).await?;
                    continue;
                }
                write_reply(call_native(ctx, op, params).await).await?;
                continue;
            }
        }
        core.write_all(&line).await?;
    }
}
