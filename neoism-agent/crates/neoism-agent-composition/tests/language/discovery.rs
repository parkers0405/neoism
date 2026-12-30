use futures::future::BoxFuture;
use neoism_agent_composition::{
    execute, ExecutionResult, Limits, ToolDescriptor, ToolHost,
};
use serde_json::{json, Value};
use std::sync::{atomic::AtomicBool, Arc};

struct DiscoveryHost(Value);

#[tokio::test]
async fn large_catalog_to_exact_call_and_deep_host_data_in_one_run() {
    struct Catalog;
    impl ToolHost for Catalog {
        fn catalog(&self) -> Vec<ToolDescriptor> {
            (0..520).map(|i| ToolDescriptor {
                path: format!("ns{}.item-{i}", i % 4),
                description: "synthetic tool ".repeat(24),
                signature: "(id: number)".into(),
            }).collect()
        }
        fn call(&self, path: String, input: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
            assert_eq!(path, "ns3.item-519");
            assert_eq!(input, json!({"id": 42}));
            Box::pin(async move {
                let mut tree = json!(42);
                for _ in 0..200 { tree = Value::Array(vec![tree]); }
                Ok(tree)
            })
        }
    }
    let result = execute(r#"
        const row = search({namespace:'ns3',query:'item-519'}).tools[0];
        if (row.signature !== '(id: number)' || describe('tools.ns3.secret') !== null) return false;
        let data = await tools[row.path]({id:42});
        let i = 0; while (i < 200) { data = data[0]; i++; }
        return data;
    "#, Arc::new(Catalog), Limits::default(), Arc::new(AtomicBool::new(false))).await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, 42);
    assert_eq!(result.tool_calls.len(), 1);
}

impl ToolHost for DiscoveryHost {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor {
            path: "test.echo".into(),
            description: "Echo test input".into(),
            signature: "test.echo(input: unknown): Promise<ToolResult>".into(),
        }]
    }

    fn input_schema(&self, path: &str) -> Option<&Value> {
        assert_eq!(path, "test.echo", "look up schemas only for eligible paths");
        Some(&self.0)
    }

    fn call(
        &self,
        _path: String,
        _input: Value,
        _cancel: Arc<AtomicBool>,
    ) -> BoxFuture<'static, Result<Value, String>> {
        panic!("discovery must not dispatch a tool call")
    }
}

async fn run(code: &str, schema: Value) -> ExecutionResult {
    execute(
        code,
        Arc::new(DiscoveryHost(schema)),
        Limits {
            max_calls: 0,
            ..Limits::default()
        },
        Arc::new(AtomicBool::new(false)),
    )
    .await
}

#[tokio::test]
async fn describe_is_exact_catalog_only_and_independent_of_tool_calls() {
    let schema = json!({
        "type": "object",
        "$defs": {"count": {"type": "integer", "minimum": 9_007_199_254_740_993u64}},
        "properties": {"constructor": {"$ref": "#/$defs/count"}},
        "required": ["constructor"],
        "additionalProperties": false
    });
    let result = run(
        "const direct = describe('test.echo');
         const row = search({query: 'echo'}).tools[0];
         const fromSearch = describe(row.path);
         return {direct: direct, row: row, same: direct.inputSchemaJson === fromSearch.inputSchemaJson,
                 missing: describe('tools.test.hidden')};",
        schema.clone(),
    )
    .await;
    assert!(result.ok, "{:?}", result.error);
    assert!(result.tool_calls.is_empty());
    let value = result.value;
    assert_eq!(value["same"], true);
    assert_eq!(value["missing"], Value::Null);
    assert_eq!(value["direct"]["path"], "tools.test.echo");
    let schema_json = value["direct"]["inputSchemaJson"].as_str().unwrap();
    assert_eq!(serde_json::from_str::<Value>(schema_json).unwrap(), schema);
    assert_eq!(
        value["row"],
        json!({"path": "tools.test.echo", "description": "Echo test input",
               "signature": "test.echo(input: unknown): Promise<ToolResult>"})
    );
}

#[tokio::test]
async fn describe_rejects_oversized_schemas_without_returning_partial_json() {
    let result = run(
        "try { describe('test.echo'); } catch (error) { return error.kind; } return 'unexpected';",
        json!({"description": "x".repeat(256 * 1024)}),
    )
    .await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, "discovery");
    assert!(result.tool_calls.is_empty());
}

#[tokio::test]
async fn bracket_paths_round_trip_without_renaming_the_host_tool() {
    struct BracketHost;
    impl ToolHost for BracketHost {
        fn catalog(&self) -> Vec<ToolDescriptor> {
            vec![ToolDescriptor {
                path: "neoism.2-step".into(),
                description: "Custom tool".into(),
                signature: "tools.neoism[\"2-step\"](input: unknown)".into(),
            }]
        }
        fn call(&self, path: String, input: Value, _: Arc<AtomicBool>) -> BoxFuture<'static, Result<Value, String>> {
            assert_eq!(path, "neoism.2-step");
            Box::pin(async move { Ok(input) })
        }
    }
    let result = execute(
        "const path = search({query: '2-step'}).tools[0].path;
         const definition = describe(path);
         return {path, found: definition.path === path, result: await tools.neoism['2-step']({ok:true})};",
        Arc::new(BracketHost), Limits::default(), Arc::new(AtomicBool::new(false)),
    ).await;
    assert!(result.ok, "{:?}", result.error);
    assert_eq!(result.value, json!({"path": "tools.neoism[\"2-step\"]", "found": true, "result": {"ok":true}}));
}
