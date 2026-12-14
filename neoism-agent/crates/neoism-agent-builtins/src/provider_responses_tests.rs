use super::*;

#[test]
fn replay_preserves_original_items_after_out_of_order_completion_and_restart() {
    let output = vec![
        json!({"id":"msg_1","type":"message","role":"assistant","status":"completed","phase":"commentary",
            "content":[{"type":"output_text","text":"Checking.","annotations":[]}]}),
        json!({"id":"rs_1","type":"reasoning","summary":[{"type":"summary_text","text":"Inspect code"}],"encrypted_content":"opaque-state"}),
        json!({"id":"fc_1","type":"function_call","call_id":"call_1","name":"read","arguments":"{ \"filePath\": \"src/lib.rs\" }","status":"completed"}),
        json!({"id":"msg_2","type":"message","role":"assistant","status":"completed","phase":"commentary",
            "content":[{"type":"output_text","text":"Then tests.","annotations":[]}]}),
        json!({"id":"fc_2","type":"function_call","call_id":"call_2","name":"bash","arguments":"{\"command\":\"cargo test\"}","status":"completed"}),
    ];
    let mut parser = ResponsesSseParser::default();
    let mut events = Vec::new();
    for index in [2, 0, 4, 1, 3] {
        events.extend(parser.push_line(&format!("data: {}", json!({
            "type":"response.output_item.done", "output_index":index, "item":output[index],
        }))).unwrap());
    }
    events.extend(
        parser
            .push_line(&format!(
                "data: {}",
                json!({
                    "type":"response.completed", "response":{"output":output},
                })
            ))
            .unwrap(),
    );
    let mut replay = neoism_agent_core::ProviderReplay {
        format: "openai-responses".into(),
        items: Vec::new(),
    };
    let mut captured = 0;
    for event in events {
        if let ProviderStreamEvent::ReplayItem {
            format,
            index,
            item,
        } = event
        {
            assert_eq!(format, replay.format);
            replay.record(index, item);
            captured += 1;
        }
    }
    assert_eq!(
        captured,
        output.len(),
        "terminal snapshot must not duplicate items"
    );
    let mut message = ProviderMessage::assistant_tool_call(
        "Checking.Then tests.",
        vec![
            neoism_agent_core::ProviderToolCall {
                id: "call_1".into(),
                name: "read".into(),
                input: json!({"filePath":"src/lib.rs"}),
            },
            neoism_agent_core::ProviderToolCall {
                id: "call_2".into(),
                name: "bash".into(),
                input: json!({"command":"cargo test"}),
            },
        ],
    );
    message
        .reasoning
        .push(neoism_agent_core::ProviderReasoning {
            summary: vec![json!({"type":"summary_text","text":"Inspect code"})],
            encrypted_content: "opaque-state".into(),
        });
    message.provider_replay = Some(replay);
    // Exercise the durable JSON boundary, including unknown provider fields.
    let message: ProviderMessage =
        serde_json::from_value(serde_json::to_value(message).unwrap()).unwrap();
    let body = responses_request_body(
        "gpt-6.1-sol",
        None,
        &[
            message,
            ProviderMessage::tool_result("call_1", "read", "source", false),
            ProviderMessage::tool_result("call_2", "bash", "tests passed", false),
        ],
        &[],
    );
    let items = body["input"].as_array().unwrap();
    assert_eq!(&items[..output.len()], output.as_slice());
    assert_eq!(items.len(), output.len() + 2);
    assert_eq!(items[output.len()]["call_id"], "call_1");
    assert_eq!(items[output.len() + 1]["call_id"], "call_2");
}

#[test]
fn replay_keeps_interrupted_calls_paired_and_unfinished_text_visible() {
    let mut message = ProviderMessage::assistant_tool_call(
        "Partial update",
        vec![neoism_agent_core::ProviderToolCall {
            id: "call".into(),
            name: "read".into(),
            input: json!({"filePath":"x"}),
        }],
    );
    message.provider_replay = Some(neoism_agent_core::ProviderReplay {
        format: "openai-responses".into(),
        items: vec![neoism_agent_core::ProviderReplayItem {
            index: 0,
            item: json!({
                "id":"rs", "type":"reasoning", "summary":[], "encrypted_content":"opaque",
            }),
        }],
    });
    let body = responses_request_body(
        "gpt-6.1-sol",
        None,
        &[
            message,
            ProviderMessage::tool_result("call", "read", "source", false),
        ],
        &[],
    );
    assert_eq!(body["input"][0]["id"], "rs");
    assert_eq!(body["input"][1]["content"][0]["text"], "Partial update");
    assert_eq!(body["input"][2]["call_id"], "call");
    assert_eq!(body["input"][3]["call_id"], "call");
}

#[test]
fn replay_terminal_only_snapshots_keep_final_answer_phase_and_item_identity() {
    let output = json!([{"id":"msg_final","type":"message","role":"assistant",
        "status":"completed","phase":"final_answer", "content":[{"type":"output_text","text":"Done","annotations":[]}]}]);
    let events = ResponsesSseParser::default()
        .push_line(&format!(
            "data: {}",
            json!({
                "type":"response.completed","response":{"output":output},
            })
        ))
        .unwrap();
    assert!(events.iter().any(|event| matches!(event,
        ProviderStreamEvent::ReplayItem {index:0,item,..} if item == &output[0])));
}

#[test]
fn future_reasoning_models_get_summaries_without_name_gates() {
    for model in ["future-reasoner", "gpt-6.1-sol", "openai/gpt-6.1-sol"] {
        let body = responses_request_body(model, Some("high"), &[], &[]);
        assert_eq!(
            body["reasoning"],
            json!({"effort":"high", "summary":"auto"}),
            "{model}"
        );
    }
    for model in ["gpt-4.1", "future-chat", "gpt-5-chat-latest", "gpt-5-pro"] {
        assert!(
            responses_request_body(model, None, &[], &[])
                .get("reasoning")
                .is_none(),
            "{model}"
        );
    }
    assert_eq!(
        responses_request_body("gpt-5.5", Some("none"), &[], &[])["reasoning"],
        json!({"effort":"none"})
    );
}

fn summary_deltas(events: &[ProviderStreamEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|event| match event {
            ProviderStreamEvent::ReasoningDelta { id, delta } => {
                Some((id.clone(), delta.clone()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn final_only_summary_done_events_backfill_multiple_indices_once() {
    let mut parser = ResponsesSseParser::default();
    let mut events = parser.push_line(r#"data: {"type":"response.reasoning_summary_text.done","item_id":"rs","summary_index":0,"text":"First"}"#).unwrap();
    events.extend(parser.push_line(r#"data: {"type":"response.reasoning_summary_part.done","item_id":"rs","summary_index":1,"part":{"type":"summary_text","text":"Second"}}"#).unwrap());
    let item = json!({"id":"rs", "type":"reasoning", "summary":[{"type":"summary_text","text":"First"},{"type":"summary_text","text":"Second"}]});
    events.extend(
        parser
            .push_line(&format!(
                "data: {}",
                json!({"type":"response.output_item.done","item":item})
            ))
            .unwrap(),
    );
    events.extend(
        parser
            .push_line(&format!(
                "data: {}",
                json!({"type":"response.completed","response":{"output":[item]}})
            ))
            .unwrap(),
    );
    assert_eq!(
        summary_deltas(&events),
        vec![
            ("rs:0".into(), "First".into()),
            ("rs:1".into(), "Second".into())
        ]
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, ProviderStreamEvent::ReasoningEnd { .. }))
            .count(),
        2
    );
}

#[test]
fn completed_snapshots_backfill_missing_suffix_and_final_only_parts() {
    let mut parser = ResponsesSseParser::default();
    let mut events = parser.push_line(r#"data: {"type":"response.reasoning_summary_text.delta","item_id":"rs","summary_index":0,"delta":"Check"}"#).unwrap();
    events.extend(parser.push_line(r#"data: {"type":"response.reasoning_summary_text.done","item_id":"rs","summary_index":0,"text":"Checking files"}"#).unwrap());
    events.extend(parser.push_line(r#"data: {"type":"response.completed","response":{"output":[{"id":"rs","type":"reasoning","summary":[{"type":"summary_text","text":"Checking files"},{"type":"summary_text","text":"Done"}],"encrypted_content":"SECRET"}]}}"#).unwrap());
    assert_eq!(
        summary_deltas(&events),
        vec![
            ("rs:0".into(), "Check".into()),
            ("rs:0".into(), "ing files".into()),
            ("rs:1".into(), "Done".into())
        ]
    );
}

#[test]
fn encrypted_only_snapshots_never_become_visible_text() {
    let mut parser = ResponsesSseParser::default();
    let item = json!({"id":"rs", "type":"reasoning", "summary":[], "encrypted_content":"SECRET"});
    let events = parser
        .push_line(&format!(
            "data: {}",
            json!({"type":"response.output_item.done","item":item})
        ))
        .unwrap();
    assert!(summary_deltas(&events).is_empty());
    assert!(events.iter().any(|event| matches!(event, ProviderStreamEvent::ReasoningMetadata { metadata, .. } if metadata["openai"]["encryptedContent"] == "SECRET")));
    assert!(parser
        .push_line(&format!(
            "data: {}",
            json!({"type":"response.output_item.done","item":item})
        ))
        .unwrap()
        .is_empty());
}

#[test]
fn builds_streaming_responses_request_body() {
    let body = responses_request_body(
        "gpt-5.3-codex",
        Some("high"),
        &[
            ProviderMessage::text(ProviderRole::System, "You are concise."),
            ProviderMessage::text(ProviderRole::User, "Hello"),
            ProviderMessage::assistant_tool_call(
                "Hi",
                vec![neoism_agent_core::ProviderToolCall {
                    id: "call_1".to_string(),
                    name: "read".to_string(),
                    input: json!({ "path": "README.md" }),
                }],
            ),
            ProviderMessage::tool_result("call_1", "read", "README contents", false),
        ],
        &[ToolListItem {
            id: "read".to_string(),
            description: "Read files".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                }
            }),
            output_schema: None,
        }],
    );

    assert_eq!(body["model"], "gpt-5.3-codex");
    assert_eq!(body["stream"], true);
    assert_eq!(body["store"], false);
    assert_eq!(body["instructions"], "You are concise.");
    assert_eq!(body["input"].as_array().unwrap().len(), 4);
    assert_eq!(body["input"][0]["role"], "user");
    assert_eq!(body["input"][0]["content"][0]["text"], "Hello");
    assert_eq!(body["input"][1]["role"], "assistant");
    assert_eq!(body["input"][1]["content"][0]["type"], "output_text");
    assert_eq!(body["input"][2]["type"], "function_call");
    assert_eq!(body["input"][2]["call_id"], "call_1");
    assert_eq!(body["input"][2]["name"], "read");
    assert_eq!(body["input"][2]["arguments"], "{\"path\":\"README.md\"}");
    assert_eq!(body["input"][3]["type"], "function_call_output");
    assert_eq!(body["input"][3]["call_id"], "call_1");
    assert_eq!(body["input"][3]["output"], "README contents");
    assert_eq!(body["tool_choice"], "auto");
    assert_eq!(body["parallel_tool_calls"], true);
    assert_eq!(body["tools"][0]["type"], "function");
    assert_eq!(body["tools"][0]["name"], "read");
    assert_eq!(body["reasoning"]["effort"], "high");
    assert_eq!(body["reasoning"]["summary"], "auto");
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
}

#[test]
fn responses_request_replays_encrypted_reasoning_with_store_false() {
    let mut assistant = ProviderMessage::assistant_tool_call("", Vec::new());
    assistant
        .reasoning
        .push(neoism_agent_core::ProviderReasoning {
            summary: vec![json!({
                "type": "summary_text",
                "text": "Inspected the relevant files"
            })],
            encrypted_content: "encrypted-state".to_string(),
        });

    let body = responses_request_body(
        "gpt-5.5",
        None,
        &[
            ProviderMessage::text(ProviderRole::User, "Fix it"),
            assistant,
        ],
        &[],
    );

    assert_eq!(body["store"], false);
    assert_eq!(body["input"][1]["type"], "reasoning");
    assert_eq!(body["input"][1]["encrypted_content"], "encrypted-state");
    assert_eq!(
        body["input"][1]["summary"][0]["text"],
        "Inspected the relevant files"
    );
}

#[test]
fn responses_request_body_defaults_gpt5_reasoning_summary() {
    let body = responses_request_body(
        "gpt-5.5",
        None,
        &[ProviderMessage::text(ProviderRole::User, "Hello")],
        &[],
    );

    assert_eq!(body["reasoning"]["effort"], "medium");
    assert_eq!(body["reasoning"]["summary"], "auto");
    assert_eq!(body["text"]["verbosity"], "low");
}

#[test]
fn responses_request_body_honors_configured_text_verbosity() {
    let body = responses_request_body_with_text_verbosity(
        "gpt-5.6-sol",
        Some("medium"),
        &[ProviderMessage::text(ProviderRole::User, "Hello")],
        &[],
        Some(neoism_agent_core::TextVerbosity::High),
    );

    assert_eq!(body["text"]["verbosity"], "high");
}

#[test]
fn responses_request_body_omits_text_verbosity_for_codex_and_chat_models() {
    for model in ["gpt-5.3-codex", "gpt-5.2-chat-latest", "claude-sonnet-4"] {
        let body = responses_request_body_with_text_verbosity(
            model,
            None,
            &[ProviderMessage::text(ProviderRole::User, "Hello")],
            &[],
            Some(neoism_agent_core::TextVerbosity::High),
        );
        assert!(body.get("text").is_none(), "{model}");
    }
}

#[test]
fn responses_request_body_always_has_instructions() {
    let body = responses_request_body(
        "gpt-5.5",
        None,
        &[ProviderMessage::text(ProviderRole::User, "Hello")],
        &[],
    );

    assert_eq!(body["instructions"], "You are a concise coding assistant.");
    assert_eq!(body["input"][0]["role"], "user");
}

#[test]
fn responses_request_body_includes_image_and_pdf_attachments() {
    let mut message = ProviderMessage::text(ProviderRole::User, "Inspect attachments");
    message
        .attachments
        .push(neoism_agent_core::ProviderAttachment {
            mime: "image/png".to_string(),
            url: "data:image/png;base64,abc".to_string(),
            filename: Some("shot.png".to_string()),
        });
    message
        .attachments
        .push(neoism_agent_core::ProviderAttachment {
            mime: "application/pdf".to_string(),
            url: "data:application/pdf;base64,def".to_string(),
            filename: Some("report.pdf".to_string()),
        });

    let body = responses_request_body("gpt-5.5", None, &[message], &[]);
    let content = body["input"][0]["content"].as_array().unwrap();

    assert_eq!(content[0]["type"], "input_text");
    assert_eq!(content[0]["text"], "Inspect attachments");
    assert_eq!(content[1]["type"], "input_image");
    assert_eq!(content[1]["image_url"], "data:image/png;base64,abc");
    assert_eq!(content[2]["type"], "input_file");
    assert_eq!(content[2]["filename"], "report.pdf");
    assert_eq!(content[2]["file_data"], "data:application/pdf;base64,def");
}

#[test]
fn parses_responses_function_call_events() {
    let mut parser = ResponsesSseParser::default();
    let started = parser
        .push_line(
            r#"data: {"type":"response.output_item.added","item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read","arguments":""}}"#,
        )
        .unwrap();
    assert!(matches!(
        &started[..],
        [ProviderStreamEvent::ToolInputStart { id, name }]
            if id == "call_1" && name == "read"
    ));
    let deltas = parser
        .push_line(
            r#"data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"path\":\"READ"}"#,
        )
        .unwrap();
    assert!(matches!(
        &deltas[..],
        [ProviderStreamEvent::ToolInputDelta { id, delta }]
            if id == "call_1" && delta == "{\"path\":\"READ"
    ));
    let events = parser
            .push_line(
                r#"data: {"type":"response.output_item.done","item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read","arguments":"{\"path\":\"README.md\"}"}}"#,
            )
            .unwrap();

    assert_eq!(events.len(), 2);
    assert!(matches!(
        &events[0],
        ProviderStreamEvent::ToolInputEnd { id } if id == "call_1"
    ));
    match &events[1] {
        ProviderStreamEvent::ToolCall { id, name, input } => {
            assert_eq!(id, "call_1");
            assert_eq!(name, "read");
            assert_eq!(input["path"], "README.md");
        }
        other => panic!("expected tool call, got {other:?}"),
    }

    let finish = parser
        .push_line(
            r#"data: {"type":"response.completed","response":{"status":"completed"}}"#,
        )
        .unwrap();
    match &finish[0] {
        ProviderStreamEvent::FinishStep { finish, .. } => {
            assert_eq!(finish.as_deref(), Some("tool-calls"));
        }
        other => panic!("expected finish step, got {other:?}"),
    }
}

#[test]
fn preserves_raw_patch_arguments_as_patch_text() {
    let mut parser = ResponsesSseParser::default();
    assert!(matches!(
        &parser
            .push_line(
                r#"data: {"type":"response.output_item.added","item":{"id":"fc_patch","type":"function_call","call_id":"call_patch","name":"apply_patch","arguments":""}}"#,
            )
            .unwrap()[..],
        [ProviderStreamEvent::ToolInputStart { id, name }]
            if id == "call_patch" && name == "apply_patch"
    ));
    let events = parser
            .push_line(
                r#"data: {"type":"response.output_item.done","item":{"id":"fc_patch","type":"function_call","call_id":"call_patch","name":"apply_patch","arguments":"*** Begin Patch\n*** Update File: TASK.md\n@@\n-old\n+new\n*** End Patch"}}"#,
            )
            .unwrap();

    assert_eq!(events.len(), 2);
    assert!(matches!(
        &events[0],
        ProviderStreamEvent::ToolInputEnd { id } if id == "call_patch"
    ));
    match &events[1] {
        ProviderStreamEvent::ToolCall { id, name, input } => {
            assert_eq!(id, "call_patch");
            assert_eq!(name, "apply_patch");
            assert!(input["patchText"]
                .as_str()
                .unwrap()
                .contains("*** Update File: TASK.md"));
        }
        other => panic!("expected tool call, got {other:?}"),
    }
}

#[test]
fn emits_a_responses_tool_call_once_across_both_done_events() {
    let mut parser = ResponsesSseParser::default();
    parser
        .push_line(
            r#"data: {"type":"response.output_item.added","item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read","arguments":""}}"#,
        )
        .unwrap();
    let arguments_done = parser
        .push_line(
            r#"data: {"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":"{\"path\":\"README.md\"}"}"#,
        )
        .unwrap();
    assert_eq!(
        arguments_done
            .iter()
            .filter(|event| matches!(event, ProviderStreamEvent::ToolCall { .. }))
            .count(),
        1
    );

    let item_done = parser
        .push_line(
            r#"data: {"type":"response.output_item.done","item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read","arguments":"{\"path\":\"README.md\"}"}}"#,
        )
        .unwrap();
    assert!(item_done.is_empty());
}

#[test]
fn parses_output_text_delta_event_and_data_lines() {
    let mut parser = ResponsesSseParser::default();

    assert!(parser
        .push_line("event: response.output_text.delta")
        .unwrap()
        .is_empty());
    let events = parser
        .push_line(r#"data: {"type":"response.output_text.delta","delta":"Hel"}"#)
        .unwrap();

    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], ProviderStreamEvent::TextStart { .. }));
    match &events[1] {
        ProviderStreamEvent::TextDelta { id, delta } => {
            assert_eq!(id, TEXT_ID);
            assert_eq!(delta, "Hel");
        }
        other => panic!("expected text delta, got {other:?}"),
    }
}

#[test]
fn parses_reasoning_delta_if_present() {
    let events = parse_responses_sse_line(
        r#"data: {"type":"response.reasoning_text.delta","delta":"thinking"}"#,
    )
    .unwrap();

    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0],
        ProviderStreamEvent::ReasoningStart { .. }
    ));
    match &events[1] {
        ProviderStreamEvent::ReasoningDelta { id, delta } => {
            assert_eq!(id, REASONING_ID);
            assert_eq!(delta, "thinking");
        }
        other => panic!("expected reasoning delta, got {other:?}"),
    }
}

#[test]
fn parses_reasoning_summary_events() {
    let mut parser = ResponsesSseParser::default();
    let added = parser
            .push_line(
                r#"data: {"type":"response.output_item.added","output_index":0,"item":{"id":"rs_1","type":"reasoning","summary":[]}}"#,
            )
            .unwrap();

    assert_eq!(added.len(), 1);
    match &added[0] {
        ProviderStreamEvent::ReasoningStart { id } => assert_eq!(id, "rs_1:0"),
        other => panic!("expected reasoning start, got {other:?}"),
    }

    assert!(parser
        .push_line(
            r#"data: {"type":"response.reasoning_summary_part.added","item_id":"rs_1","summary_index":0}"#,
        )
        .unwrap()
        .is_empty());

    let delta = parser
        .push_line(
            r#"data: {"type":"response.reasoning_summary_text.delta","item_id":"rs_1","summary_index":0,"delta":"checking files"}"#,
        )
        .unwrap();

    assert_eq!(delta.len(), 1);
    match &delta[0] {
        ProviderStreamEvent::ReasoningDelta { id, delta } => {
            assert_eq!(id, "rs_1:0");
            assert_eq!(delta, "checking files");
        }
        other => panic!("expected reasoning delta, got {other:?}"),
    }

    let done = parser
            .push_line(
                r#"data: {"type":"response.output_item.done","output_index":0,"item":{"id":"rs_1","type":"reasoning","summary":[{"type":"summary_text","text":"checking files"}],"encrypted_content":"ciphertext"}}"#,
            )
            .unwrap();

    assert_eq!(done.len(), 3);
    match &done[0] {
        ProviderStreamEvent::ReasoningMetadata { id, metadata } => {
            assert_eq!(id, "rs_1:0");
            assert_eq!(metadata["openai"]["encryptedContent"], "ciphertext");
            assert_eq!(metadata["openai"]["summary"][0]["text"], "checking files");
        }
        other => panic!("expected reasoning metadata, got {other:?}"),
    }
    match &done[1] {
        ProviderStreamEvent::ReasoningEnd { id } => assert_eq!(id, "rs_1:0"),
        other => panic!("expected reasoning end, got {other:?}"),
    }
    assert!(matches!(&done[2], ProviderStreamEvent::ReplayItem {index:0,item,..}
        if item["id"] == "rs_1" && item["encrypted_content"] == "ciphertext"));
}

#[test]
fn parses_completed_with_usage_and_closes_open_parts() {
    let mut parser = ResponsesSseParser::default();
    let _ = parser
        .push_line(r#"data: {"type":"response.output_text.delta","delta":"ok"}"#)
        .unwrap();
    let _ = parser
        .push_line(r#"data: {"type":"response.reasoning_text.delta","delta":"why"}"#)
        .unwrap();

    let events = parser
            .push_line(
                r#"data: {"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":9,"output_tokens":4,"output_tokens_details":{"reasoning_tokens":2}}}}"#,
            )
            .unwrap();

    assert_eq!(events.len(), 4);
    assert!(matches!(events[0], ProviderStreamEvent::TextEnd { .. }));
    assert!(matches!(
        events[1],
        ProviderStreamEvent::ReasoningEnd { .. }
    ));
    match &events[2] {
        ProviderStreamEvent::FinishStep {
            finish,
            input_tokens,
            output_tokens,
            reasoning_tokens,
            ..
        } => {
            assert_eq!(finish.as_deref(), Some("stop"));
            assert_eq!(*input_tokens, 9);
            assert_eq!(*output_tokens, 4);
            assert_eq!(*reasoning_tokens, 2);
        }
        other => panic!("expected finish step, got {other:?}"),
    }
    assert!(matches!(events[3], ProviderStreamEvent::Finish { .. }));
}

#[test]
fn parses_incomplete_event_as_continuable_finish() {
    let events = parse_responses_sse_line(
        r#"data: {"type":"response.incomplete","response":{"status":"incomplete","usage":{"input_tokens":3,"output_tokens":2}}}"#,
    )
    .unwrap();

    match &events[0] {
        ProviderStreamEvent::FinishStep {
            finish,
            input_tokens,
            output_tokens,
            ..
        } => {
            assert_eq!(finish.as_deref(), Some("incomplete"));
            assert_eq!(*input_tokens, 3);
            assert_eq!(*output_tokens, 2);
        }
        other => panic!("expected finish step, got {other:?}"),
    }
}

#[test]
fn parses_failed_event_as_error() {
    let events = parse_responses_sse_line(
        r#"data: {"type":"response.failed","response":{"error":{"message":"quota exceeded"}}}"#,
    )
    .unwrap();

    assert_eq!(events.len(), 1);
    match &events[0] {
        ProviderStreamEvent::Error { message } => assert_eq!(message, "quota exceeded"),
        other => panic!("expected error, got {other:?}"),
    }
}

#[test]
fn preserves_top_level_error_event_message() {
    // Flat shape from the Responses API, framed with an explicit SSE event name.
    let mut parser = ResponsesSseParser::default();
    assert!(parser.push_line("event: error").unwrap().is_empty());
    let events = parser
        .push_line(
            r#"data: {"type":"error","code":"invalid_image","message":"Image exceeds the 20 MB limit","param":null,"sequence_number":3}"#,
        )
        .unwrap();
    assert_eq!(events.len(), 1);
    match &events[0] {
        ProviderStreamEvent::Error { message } => {
            assert_eq!(message, "Image exceeds the 20 MB limit")
        }
        other => panic!("expected error, got {other:?}"),
    }

    // Nested shape, without an SSE `event:` line.
    let events = parse_responses_sse_line(
        r#"data: {"type":"error","error":{"type":"invalid_request_error","message":"context too long"}}"#,
    )
    .unwrap();
    assert_eq!(events.len(), 1);
    match &events[0] {
        ProviderStreamEvent::Error { message } => assert_eq!(message, "context too long"),
        other => panic!("expected error, got {other:?}"),
    }
}

#[test]
fn ignores_unknown_events() {
    let mut parser = ResponsesSseParser::default();

    assert!(parser
        .push_line("event: response.created")
        .unwrap()
        .is_empty());
    assert!(parser
        .push_line(r#"data: {"type":"response.created","id":"resp_123"}"#)
        .unwrap()
        .is_empty());
    assert!(parser.push_line(": keep-alive").unwrap().is_empty());
}

#[test]
fn responses_request_body_ultra_maps_to_max_effort_on_gpt56() {
    // GPT-5.6 ultra rides the wire as effort "max" (Codex's Ultra => Max);
    // no `multi_agent` body param — the Codex service rejects it.
    let body = responses_request_body("gpt-5.6-sol", Some("ultra"), &[], &[]);
    assert_eq!(body["reasoning"]["effort"], serde_json::json!("max"));
    assert!(body.get("multi_agent").is_none());

    // Older models: ultra degrades to the deepest broadly-supported effort.
    let body = responses_request_body("gpt-5.5", Some("ultra"), &[], &[]);
    assert!(body.get("multi_agent").is_none());
    assert_eq!(body["reasoning"]["effort"], serde_json::json!("xhigh"));
}

#[test]
fn responses_request_body_ultra_injects_delegation_instructions() {
    let task_tool = ToolListItem {
        id: "task".to_string(),
        description: "spawn a sub-agent".to_string(),
        parameters: serde_json::json!({"type": "object", "properties": {}}),
        output_schema: None,
    };
    let body =
        responses_request_body("gpt-5.6-sol", Some("ultra"), &[], &[task_tool.clone()]);
    let instructions = body["instructions"].as_str().unwrap_or_default();
    assert!(instructions.contains("multi-agent delegation is active"));

    // Without the task tool there is nothing to delegate to — no injection.
    let body = responses_request_body("gpt-5.6-sol", Some("ultra"), &[], &[]);
    let instructions = body["instructions"].as_str().unwrap_or_default();
    assert!(!instructions.contains("multi-agent delegation"));

    // Non-ultra requests are untouched.
    let body = responses_request_body("gpt-5.6-sol", Some("high"), &[], &[task_tool]);
    let instructions = body["instructions"].as_str().unwrap_or_default();
    assert!(!instructions.contains("multi-agent delegation"));
}
