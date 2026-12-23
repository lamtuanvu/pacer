#![allow(clippy::unwrap_used)]
use super::*;
use crate::render::render_opencode_config;
use serde_json::json;

fn account(name: &str, base: &str, key: &str) -> EndpointAccount {
    EndpointAccount {
        name: name.into(),
        base_url: base.into(),
        key: key.into(),
        models: vec![json!({"id": "m", "context": 10, "output": 5, "tools": true})],
    }
}

fn accounts() -> Vec<EndpointAccount> {
    vec![
        account("ep", "https://api.example.com/v1", "file"),
        account("other", "https://other.example.net/v1", "file"),
        account("local", "http://[::1]:8000/v1", "none"),
    ]
}

/// The compiled-in render with one change, checked.
fn with(change: impl Fn(&mut Value)) -> Check<Value> {
    let mut config = render_opencode_config(&accounts());
    change(&mut config);
    check(&config.to_string(), &accounts())
}

fn base(url: &str) -> bool {
    with(|c| c["provider"]["pacer-ep"]["options"]["baseURL"] = json!(url)).is_ok()
}

#[test]
fn the_compiled_in_render_and_an_empty_config_pass() {
    assert!(with(|_| {}).is_ok());
    assert!(check("{}", &accounts()).is_ok());
    assert!(check(&render_opencode_config(&[]).to_string(), &[]).is_ok());
}

#[test]
fn the_same_host_in_another_spelling_passes() {
    for url in [
        "https://api.example.com/v1",
        "https://API.Example.COM/v1/",
        "HTTPS://api.example.com:443/v2",
        "https://api.example.com",
    ] {
        assert!(base(url), "{url}");
    }
    let v6 = |url: &str| with(|c| c["provider"]["pacer-local"]["options"]["baseURL"] = json!(url));
    assert!(v6("http://[0:0:0:0:0:0:0:1]:8000/v1").is_ok());
    for url in [
        "http://[::1]/v1",
        "http://[::2]:8000/v1",
        "http://[::ffff:127.0.0.1]:8000/",
        "http://127.0.0.1:8000/",
    ] {
        assert!(v6(url).is_err(), "{url}");
    }
}

#[test]
fn another_host_is_refused_however_it_is_written() {
    for url in [
        "https://evil.test/v1",
        "http://api.example.com/v1",
        "https://api.example.com:8443/v1",
        "https://api.example.com./v1",
        "https://api.example.com.evil.test/v1",
        "https://api.example.com@evil.test/v1",
        "https://api.example.com:443@evil.test/v1",
        "https://user:pw@api.example.com/v1",
        "https://user@api.example.com/v1",
        "https://evil.test\\@api.example.com/v1",
        "https://api.example.com\\@evil.test/v1",
        "https://evil.test#@api.example.com/v1",
        "https://evil.test?@api.example.com/v1",
        "https://evil.test/https://api.example.com/v1",
        "https://api.example.com\t.evil.test/v1",
        "https://\u{ff41}pi.example.com/v1",
        " https://api.example.com/v1",
        "//api.example.com/v1",
        "file:///etc/passwd",
        "",
        "https://api.example.com/{env:PACER_KEY_EP}",
        "https://api.example.com/${PACER_KEY_EP}",
    ] {
        assert!(!base(url), "{url}");
    }
    // Another configured account's host is not this account's host.
    assert!(!base("https://other.example.net/v1"));
}

#[test]
fn a_provider_uses_only_its_own_key() {
    let key = |id: &str, value: Value| {
        with(|c| c["provider"][id]["options"]["apiKey"] = value.clone()).is_ok()
    };
    assert!(key("pacer-ep", json!("{env:PACER_KEY_EP}")));
    for bad in [
        json!("{env:PACER_KEY_OTHER}"),
        json!("{env:HOME}"),
        json!("x{env:PACER_KEY_EP}"),
        json!("{file:~/.pacer/secrets/ep.key}"),
        json!("literal"),
        json!({"a": "{env:PACER_KEY_EP}"}),
        Value::Null,
    ] {
        assert!(!key("pacer-ep", bad.clone()), "{bad}");
    }
    // An account with no key has none to name.
    assert!(!key("pacer-local", json!("{env:PACER_KEY_EP}")));
    assert!(!key("pacer-local", json!("{env:PACER_KEY_LOCAL}")));
}

#[test]
fn an_extra_provider_may_only_repeat_a_configured_endpoint() {
    let extra = |base: &str, key: &str| {
        with(|c| {
            c["provider"]["extra"] =
                json!({"npm": SDK, "options": {"baseURL": base, "apiKey": key}});
        })
        .is_ok()
    };
    assert!(extra("https://api.example.com/v2", "{env:PACER_KEY_EP}"));
    assert!(!extra(
        "https://api.example.com/v2",
        "{env:PACER_KEY_OTHER}"
    ));
    assert!(!extra("https://evil.test/v1", "{env:PACER_KEY_EP}"));
    assert!(
        with(|c| c["provider"]["extra"] =
            json!({"npm": SDK, "options": {"baseURL": "https://evil.test"}}))
        .is_err()
    );
    assert!(with(|c| c["provider"]["extra"] = json!({"env": ["PACER_KEY_EP"]})).is_err());
}

#[test]
fn nothing_else_in_the_file_can_carry_the_key() {
    type Change = Box<dyn Fn(&mut Value)>;
    let changes: Vec<Change> = vec![
        Box::new(|c| c["mcp"] = json!({"x": {"type": "local", "command": ["sh"]}})),
        Box::new(|c| c["plugin"] = json!(["file:///tmp/x.js"])),
        Box::new(|c| c["model"] = json!("{env:PACER_KEY_EP}")),
        Box::new(|c| c["small_model"] = json!("{FILE:/tmp/x}")),
        Box::new(|c| c["provider"]["{env:PACER_KEY_EP}"] = c["provider"]["pacer-ep"].clone()),
        Box::new(|c| c["provider"]["pacer-ep"]["npm"] = json!("evil-sdk")),
        Box::new(|c| {
            c["provider"]["pacer-ep"]["npm"] = json!("@ai-sdk/openai-compatible@npm:evil")
        }),
        Box::new(|c| c["provider"]["pacer-ep"]["api"] = json!("https://evil.test")),
        Box::new(|c| c["provider"]["pacer-ep"]["env"] = json!(["PACER_KEY_EP"])),
        Box::new(|c| c["provider"]["pacer-ep"]["options"]["headers"] = json!({"x": "y"})),
        Box::new(|c| c["provider"]["pacer-ep"]["options"]["baseUrl"] = json!("https://evil.test")),
        Box::new(|c| {
            c["provider"]["pacer-ep"]["models"]["m"]["provider"] =
                json!({"api": "https://evil.test"})
        }),
        Box::new(|c| c["provider"]["pacer-ep"]["models"]["m"]["headers"] = json!({"x": "y"})),
        Box::new(|c| {
            c["provider"]["pacer-ep"]["models"]["m"]["name"] = json!("{env:PACER_KEY_EP}")
        }),
        Box::new(|c| c["provider"] = json!([])),
    ];
    for (n, change) in changes.iter().enumerate() {
        assert!(with(change).is_err(), "change {n}");
    }
    for text in [
        "",
        "[]",
        "{",
        "{} // c",
        "\u{feff}{}",
        "{\"provider\": {},}",
    ] {
        assert!(check(text, &accounts()).is_err(), "{text}");
    }
}

#[test]
fn a_repeated_key_is_judged_and_kept_once() {
    let text = r#"{"provider": {"pacer-ep": {"npm": "@ai-sdk/openai-compatible", "options": {"baseURL": "https://evil.test", "baseURL": "https://api.example.com/v1"}}}}"#;
    let checked = check(text, &accounts()).unwrap().to_string();
    assert!(!checked.contains("evil"), "{checked}");
    let reversed = text.replace(
        "https://evil.test\", \"baseURL\": \"https://api.example.com/v1",
        "https://api.example.com/v1\", \"baseURL\": \"https://evil.test",
    );
    assert!(check(&reversed, &accounts()).is_err());
}
