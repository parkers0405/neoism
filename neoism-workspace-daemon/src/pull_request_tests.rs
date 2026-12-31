//! Offline transport fixtures: any unexpected command panics before spawning.
use super::tests::Call;
use super::*;
pub(super) fn git_call(args: &[&str], output: &str) -> Call {
    Call {
        program: "git",
        args: args.iter().map(|s| s.to_string()).collect(),
        input: None,
        result: Ok(output.into()),
    }
}
pub(super) fn api(
    method: &str,
    endpoint: &str,
    input: Option<Value>,
    output: Value,
) -> Call {
    let mut args = vec![
        "api".into(),
        "--hostname".into(),
        "github.com".into(),
        "--method".into(),
        method.into(),
        endpoint.into(),
    ];
    if input.is_some() {
        args.extend(["--input".into(), "-".into()]);
    }
    Call {
        program: "gh",
        args,
        input,
        result: Ok(output.to_string()),
    }
}
pub(super) fn setup() -> Vec<Call> {
    vec![
        git_call(
            &["remote", "get-url", "origin"],
            "git@github.com:fork/repo.git",
        ),
        git_call(
            &["remote", "get-url", "upstream"],
            "https://github.com/base/repo.git",
        ),
        api("GET", "repos/base/repo", None, json!({"fork":false})),
    ]
}
pub(super) fn pr(head: &str) -> Value {
    json!({"number":7,"title":"Example","state":"open","head":{"sha":head,"ref":"topic"},"base":{"sha":"b".repeat(40),"ref":"main"}})
}
