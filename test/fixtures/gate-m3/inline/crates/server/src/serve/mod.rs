//! Fixture: HTTP door with the forward chain written inline (main before the router split).
use crate::proxy;

async fn forward_plugin_read(state: &Listener, parts: Parts, bytes: Bytes) -> Response {
    let Some(target) = state.core.target().await else {
        return proxy::unavailable(false);
    };
    proxy::forward(Request::from_parts(parts, Body::from(bytes)), target).await
}

async fn handle(state: &Listener, req: Request<Body>) -> Response {
    let ctx = state.ctx.at_now();
    if let Some(name) = req.uri().path().strip_prefix("/v3/ops/")
        && let Some(op) = state.registry.get(name)
    {
        let (parts, bytes) = split(req).await;
        let params: Value = match decode(&bytes) {
            Ok(params) => params,
            // A brace in a string must not confuse the parser: "{"
            Err(error) if error == pacer_plugin_ops::json::NESTING_FALLBACK => {
                return forward_plugin_read(state, parts, bytes).await;
            }
            Err(_) => return native_error("body is not JSON"),
        };
        if (op.name == "config.set" && crate::native::config_set_stays_forwarded(&ctx, &params))
            || crate::native::area_stays_forwarded(&ctx, op.name, &params)
        {
            let Some(target) = state.core.target().await else {
                return proxy::unavailable(false);
            };
            return proxy::forward(Request::from_parts(parts, Body::from(bytes)), target).await;
        }
        if crate::native::task_delegation_ops::is_delegation_op(op.name) {
            use crate::native::task_delegation_ops::{Admission, admit};
            return match admit(&ctx, op.name, &params) {
                Ok(Admission::Core) => {
                    let Some(target) = state.core.target().await else {
                        return proxy::unavailable(false);
                    };
                    proxy::forward(Request::from_parts(parts, Body::from(bytes)), target).await
                }
                Ok(Admission::Native(result)) => native_json(result),
                Err(error) => native_error(error),
            };
        }
        return match crate::native::client_ops::call(&ctx, op.name, params).await {
            Ok(result) => native_json(result),
            Err(error) if error.message == client_ops::FORWARD_TO_CORE => {
                let Some(target) = state.core.target().await else {
                    return proxy::unavailable(false);
                };
                proxy::forward(Request::from_parts(parts, Body::from(bytes)), target).await
            }
            Err(error) => native_error(error),
        };
    }
    // Everything the registry does not name goes to Core whole (the catalog row counts those).
    let Some(target) = state.core.target().await else {
        return proxy::unavailable(false);
    };
    proxy::forward(req, target).await
}

#[cfg(test)]
mod tests {
    fn ignored() {
        if crate::native::test_only_stays_forwarded() {
            proxy::forward(x);
        }
    }
}
