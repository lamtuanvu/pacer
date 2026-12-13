#![allow(clippy::unwrap_used)]
use super::*;

fn def(argv: &[&str], env: &[(&str, &str)]) -> ServiceDef {
    ServiceDef {
        label: "com.pacer.test.n1".into(),
        argv: argv.iter().map(|s| (*s).to_owned()).collect(),
        env: env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        log: "/tmp/p/logs/serve.log".into(),
    }
}

const NASTY: &[&str] = &[
    "a&b",
    "<x>",
    "\"quoted\"",
    "it's",
    "&amp;",
    "&lt;already",
    "100%",
    "%h %n %%",
    "$HOME",
    "$$",
    "${X}",
    "line1\nline2",
    "tab\there",
    "cr\rhere",
    "back\\slash",
    "\\n",
    "  spaces  ",
    "",
    "trailing\\",
    "é☃",
    "a\"b'c&d<e>f%g$h\ni",
];

#[test]
fn a_plist_parses_back_to_the_same_argv_and_environment() {
    for arg in NASTY {
        let d = def(&["/bin/pacer", "serve", arg], &[("PATH", arg), ("K", "v")]);
        let text = render_plist(&d).unwrap();
        assert_eq!(parse_plist(&text).unwrap(), d, "argument {arg:?}");
    }
    let all: Vec<&str> = std::iter::once("/bin/pacer")
        .chain(NASTY.iter().copied())
        .collect();
    let d = def(&all, &[]);
    assert_eq!(parse_plist(&render_plist(&d).unwrap()).unwrap(), d);
}

#[test]
fn a_plist_escapes_the_five_markup_characters() {
    let text = render_plist(&def(&["/p", "& < > \" '"], &[])).unwrap();
    assert!(text.contains("<string>&amp; &lt; &gt; &quot; &apos;</string>"));
    assert!(text.contains("ProcessType</key><string>Standard"));
    assert!(text.contains("<key>AbandonProcessGroup</key><true/>"));
    assert!(text.contains(MARKER));
}

#[test]
fn a_unit_parses_back_to_the_same_argv_and_environment() {
    for arg in NASTY {
        let d = def(&["/bin/pacer", "serve", arg], &[("PATH", arg), ("K", "v")]);
        let text = render_unit(&d).unwrap();
        assert_eq!(parse_unit(&text).unwrap(), d, "argument {arg:?}");
    }
    let all: Vec<&str> = std::iter::once("/bin/pacer")
        .chain(NASTY.iter().copied())
        .collect();
    let d = def(&all, &[("A", "x$y%z\nw")]);
    assert_eq!(parse_unit(&render_unit(&d).unwrap()).unwrap(), d);
}

#[test]
fn a_unit_never_contains_an_unescaped_newline_percent_or_dollar_in_a_value() {
    let text = render_unit(&def(&["/p", "a\nb", "100%", "$HOME"], &[("E", "x%y")])).unwrap();
    let exec = text.lines().find(|l| l.starts_with("ExecStart=")).unwrap();
    assert_eq!(exec, "ExecStart=\"/p\" \"a\\nb\" \"100%%\" \"$$HOME\"");
    assert!(text.contains("Environment=\"E=x%%y\"\n"));
    assert!(text.contains("KillMode=process"));
    assert!(text.contains("Restart=always"));
    // Every physical line is a directive, a comment, a header or blank.
    for line in text.lines() {
        assert!(
            line.is_empty() || line.starts_with(['#', '[']) || line.contains('='),
            "stray line {line:?}"
        );
    }
}

#[test]
fn values_the_formats_cannot_carry_are_refused() {
    for bad in ["nul\0byte", "bell\u{7}"] {
        assert!(render_plist(&def(&["/p", bad], &[])).is_err());
        assert!(render_unit(&def(&["/p", bad], &[])).is_err());
    }
    assert!(render_plist(&def(&[], &[])).is_err());
    assert!(render_unit(&def(&["/p"], &[("A=B", "v")])).is_err());
}

#[test]
fn a_file_without_the_marker_is_not_a_pacer_registration() {
    assert!(parse_plist("<plist><dict/></plist>").is_err());
    assert!(parse_unit("[Service]\nExecStart=/bin/true\n").is_err());
}
