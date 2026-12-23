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
        "HTTPS://api.example.com:443/v1",
        "https://api.example.com/v1/chat",
        "https://api.example.com/x/../v1",
        "https://api.example.com/x/%2e%2E/v1/./chat/",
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

/// On a shared gateway another path is another customer.
#[test]
fn another_path_on_the_same_host_is_refused() {
    let gateway = "https://gw.example.com/v1/MINE/openai";
    let at = |configured: &str, base: &str| {
        let accounts = [account("ep", configured, "file")];
        let mut config = render_opencode_config(&accounts);
        config["provider"]["pacer-ep"]["options"]["baseURL"] = json!(base);
        check(&config.to_string(), &accounts).is_ok()
    };
    let host = "https://gw.example.com";
    for path in [
        "/v1/MINE/openai/",
        "/v1/MINE/openai/x/y",
        "/v1/EVIL/../MINE/openai",
    ] {
        assert!(at(gateway, &format!("{host}{path}")), "{path}");
        assert!(
            at(&format!("{gateway}/"), &format!("{host}{path}")),
            "{path}"
        );
    }
    assert!(at(&format!("{gateway}/"), gateway));
    assert!(at(host, &format!("{host}/v1")));
    for path in [
        "",
        "/",
        "/v1",
        "/v1/EVIL/openai",
        "/v1/MINE/openai-evil",
        "/v1/MINE/open",
        "/v1/MINE/openai/..",
        "/v1/MINE/openai/../../EVIL/openai",
        "/v1/MINE/openai/%2e%2e/%2E./EVIL",
        "/v1/MINE/openai/..%2f..%2fEVIL",
        "/v1/MINE/openai/..%2F..%2FEVIL",
        "/v1/MINE%2Fopenai",
        "/v1/MINE/openai/%252e%252e/EVIL",
        "/v1/MINE/openai/..;/EVIL",
        "/v1/MINE/openai//EVIL",
        "/v1/MINE/openai//",
        "//v1/MINE/openai",
        "/v1//MINE/openai",
        "/v1/mine/openai",
        "/V1/MINE/openai",
        "/v1/MINE/openai?account=EVIL",
        "/v1/MINE/openai#x",
        "/v1/MINE/openai/x?",
    ] {
        assert!(!at(gateway, &format!("{host}{path}")), "{path}");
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
fn a_provider_that_is_no_configured_account_is_refused() {
    let entry = |base: &str| json!({"npm": SDK, "options": {"baseURL": base}});
    // Even at a configured address: `openai` there would send the person's own OpenAI key to it.
    for id in ["extra", "openai", "pacer-ghost", "ep", "PACER-EP"] {
        for base in ["https://api.example.com/v1", "https://evil.test/v1"] {
            assert!(
                with(|c| c["provider"][id] = entry(base)).is_err(),
                "{id} {base}"
            );
        }
    }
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
fn permission_and_interleaved_pass_with_the_values_opencode_knows() {
    let permission = |v: Value| with(|c| c["permission"] = v.clone()).is_ok();
    assert!(permission(json!("allow")));
    assert!(permission(
        json!({"edit": "deny", "bash": {"git *": "allow", "*": "ask"}})
    ));
    for bad in [
        json!("yes"),
        json!(["allow"]),
        json!({"bash": {"{env:PACER_KEY_EP}": "ask"}}),
        json!(null),
    ] {
        assert!(!permission(bad.clone()), "{bad}");
    }
    let interleaved = |v: Value| {
        with(|c| c["provider"]["pacer-ep"]["models"]["m"]["interleaved"] = v.clone()).is_ok()
    };
    assert!(interleaved(json!(true)) && interleaved(json!({"field": "reasoning_content"})));
    for bad in [
        json!("x"),
        json!({"field": 1}),
        json!({"field": "a", "api": "b"}),
        json!({}),
    ] {
        assert!(!interleaved(bad.clone()), "{bad}");
    }
}

#[test]
fn a_refusal_names_the_key_and_repeats_nothing_else() {
    let refused = |change: &dyn Fn(&mut Value)| with(change).unwrap_err();
    let ep = |c: &mut Value, part: &str, key: &str| {
        c["provider"]["pacer-ep"][part][key] = json!({"a": "secret-text"})
    };
    assert_eq!(
        refused(&|c| c["mcp"] = json!({})),
        "the setting `mcp` is not allowed"
    );
    assert_eq!(
        refused(&|c| c["provider"]["pacer-ep"]["api"] = json!("x")),
        "the provider field `api` is not allowed"
    );
    assert_eq!(
        refused(&|c| ep(c, "options", "headers")),
        "the provider option `headers` is not allowed"
    );
    assert_eq!(
        refused(&|c| c["provider"]["pacer-ep"]["models"]["m"]["variants"] = json!({})),
        "the model field `variants` is not allowed"
    );
    for odd in [
        "a b",
        "x\u{1b}[31m",
        "",
        "sk/secret",
        "sk-endpoint-SECRET",
        "sk0123456789",
        &"k".repeat(41),
    ] {
        assert_eq!(
            refused(&|c| c[odd] = json!(1)),
            "the setting with an unusual name is not allowed"
        );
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
