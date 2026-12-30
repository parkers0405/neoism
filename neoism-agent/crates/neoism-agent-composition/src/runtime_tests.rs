//! Private-state regressions verify failed admission leaves the actual shared
//! container unchanged even when fatal limits prevent a script inspecting it.
use super::*;
struct NoHost;
impl ToolHost for NoHost {
    fn catalog(&self) -> Vec<ToolDescriptor> {
        vec![]
    }
    fn call(
        &self,
        _: String,
        _: Value,
        _: Arc<AtomicBool>,
    ) -> BoxFuture<'static, Result<Value, String>> {
        Box::pin(async { Err("unused host".into()) })
    }
}
fn engine() -> Engine {
    Engine {
        sync_turn: false,
        raw_reasons: true,
        class_defs: Default::default(),
        computed_methods: Default::default(),
        source: Arc::from(""),
        host: Arc::new(NoHost),
        catalog: Arc::new(vec![]),
        limits: Arc::new(Limits::default()),
        local: Arc::new(AtomicBool::new(false)),
        external: Arc::new(AtomicBool::new(false)),
        deadline: None,
        semaphore: Arc::new(Semaphore::new(8)),
        run_id: None,
        parked: None,
        state: Arc::new(Mutex::new(State {
            instances: Default::default(),
            rng: None,
            fatal: None,
            function_ids: 0,
            byte_codecs: byte_codec::Heap::default(),
            arrays: vec![],
            holes: Default::default(),
            template_sites: Default::default(),
            integrity: Default::default(),
            attributes: Default::default(),
            prototypes: Default::default(),
            null_prototypes: Default::default(),
            caught_errors: std::collections::BTreeSet::new(),
            script_errors: Vec::new(),
            objects: vec![],
            getters: Default::default(),
            iterator_methods: Default::default(),
            symbol_records: Default::default(),
            literal_order: Default::default(),
            async_iterator_methods: Default::default(),
            envs: vec![Env {
                parent: None,
                vars: BTreeMap::new(),
            }],
            steps: 0,
            yield_at: 128,
            allocated: 0,
            logs: vec![],
            log_bytes: 0,
            console: Default::default(),
            records: vec![],
            promises: vec![],
            generators: vec![],
            running_generators: 0,
            generator_pull_tails: BTreeMap::new(),
            regex: regex::Heap::default(),
            date_updates: Default::default(),
            urls: web_url::Heap::default(),
            search_params: web_url::ParamsHeap::default(),
            headers: Default::default(),
            collections: collection::Heap::default(),
            collection_iterators: Vec::new(),
            pending_host_calls: BTreeMap::new(),
            jobs: BTreeMap::new(),
            tasks: vec![],
            aborts: vec![],
            truncated: false,
        })),
    }
}

#[test]
fn pause_blockers_are_bounded_and_exclude_checkpointable_calls() {
    let engine = engine();
    let pause = PauseHandle::default();
    *pause.observer.0.lock().unwrap() = Arc::downgrade(&engine.state);
    {
        let mut state = engine.state.lock().unwrap();
        for index in 0..9 {
            state.records.push(CallRecord {
                id: format!("call_{}", index + 1),
                path: "neoism.edit".into(),
                input: serde_json::json!({"secret": "argument"}),
                status: if index == 3 { "completed" } else { "running" }.into(),
                error: None,
            });
        }
        state.pending_host_calls.extend([
            (0, PendingHostCall::Queued { record: 0 }),
            (1, PendingHostCall::Observe { record: 1, handle: "private handle".into() }),
            (2, PendingHostCall::Replay { record: 2 }),
        ]);
    }
    assert_eq!(serde_json::to_value(pause.pending_tools()).unwrap(), serde_json::json!([
        {"id":"call_5","path":"neoism.edit"},
        {"id":"call_6","path":"neoism.edit"},
        {"id":"call_7","path":"neoism.edit"},
        {"id":"call_8","path":"neoism.edit"},
    ]));
    drop(engine);
    assert!(pause.pending_tools().is_empty());
}

fn array_id(value: V) -> usize {
    let V::Array(id) = value else {
        panic!("expected array")
    };
    id
}
fn object_id(value: V) -> usize {
    let V::Object(id) = value else {
        panic!("expected object")
    };
    id
}

#[test]
fn spread_admits_copies_and_rechecks_prototype_keys_before_advancing() {
    for failure in ["data", "fuel", "prototype"] {
        let mut engine = engine();
        let operand = Expr { at: 0, kind: E::Name("source".into()) };
        let (kind, value, expected) = match failure {
            "data" => {
                let value = engine.array(vec![V::Tool("a".repeat(256))]).unwrap();
                Arc::make_mut(&mut engine.limits).max_data_bytes = Some(engine.state.lock().unwrap().allocated + 64);
                (E::SpreadArray(vec![(true, operand)]), value, "limit")
            }
            "fuel" => {
                let value = engine.object(BTreeMap::from([("a".into(), V::Null)])).unwrap();
                Arc::make_mut(&mut engine.limits).max_steps = Some(engine.state.lock().unwrap().steps + 1);
                (E::SpreadObject(vec![(None, operand)]), value, "limit")
            }
            _ => {
                // Public script/JSON ingress rejects these keys; seed the heap
                // directly to exercise the spread boundary's own check.
                engine.state.lock().unwrap().objects.push(BTreeMap::from([("__proto__".into(), V::Null)]));
                (E::SpreadObject(vec![(None, operand)]), V::Object(0), "security")
            }
        };
        let mut draft = SpreadDraft::new(&kind).unwrap();
        assert_eq!(draft.accept(&engine, &kind, value, 0, 0).unwrap_err().kind, expected);
        assert_eq!(draft.next(), 0);
    }
}

#[test]
fn call_spread_charges_owned_copies_and_per_entry_fuel() {
    for low_fuel in [false, true] {
        let mut engine = engine();
        let callee = Box::new(Expr { at: 0, kind: E::Name("f".into()) });
        let operand = Expr { at: 0, kind: E::Name("source".into()) };
        let kind = E::SpreadCall(callee, vec![(true, operand)], None);
        let array = engine.array(vec![V::Tool("a".repeat(256))]).unwrap();
        if low_fuel {
            Arc::make_mut(&mut engine.limits).max_steps = Some(engine.state.lock().unwrap().steps + 1);
        } else {
            Arc::make_mut(&mut engine.limits).max_data_bytes = Some(engine.state.lock().unwrap().allocated + 64);
        }
        let mut draft = SpreadDraft::new(&kind).unwrap();
        assert_eq!(draft.accept(&engine, &kind, array, 0, 0).unwrap_err().kind, "limit");
        assert_eq!(draft.next(), 0);
        assert!(draft.finish_arguments().is_empty());
    }
}

#[test]
fn push_cycle_rejection_is_all_or_nothing() {
    let engine = engine();
    let id = array_id(engine.array(vec![V::Num(1.0)]).unwrap());
    let capacity = engine.state.lock().unwrap().arrays[id].capacity();
    let error = engine
        .mutate(Mutation::ExtendArray(id, vec![V::Num(2.0), V::Array(id)], false))
        .unwrap_err();
    assert_eq!(error.kind, "security");
    let state = engine.state.lock().unwrap();
    assert_eq!(state.arrays[id].len(), 1);
    assert_eq!(state.arrays[id].capacity(), capacity);
    assert!(matches!(state.arrays[id][0], V::Num(1.0)));
}
#[test]
fn push_data_fuel_deadline_and_cancel_failures_do_not_allocate_or_append() {
    for failure in ["data", "fuel", "timeout", "cancel"] {
        let mut engine = engine();
        let id = array_id(engine.array(vec![V::Num(1.0)]).unwrap());
        let mut limits = Limits::default();
        match failure {
            "data" => limits.max_data_bytes = Some(engine.state.lock().unwrap().allocated + 64),
            "fuel" => limits.max_steps = Some(engine.state.lock().unwrap().steps + 1),
            "timeout" => engine.deadline = Some(Instant::now()),
            "cancel" => engine.external.store(true, Ordering::Relaxed),
            _ => unreachable!(),
        }
        engine.limits = Arc::new(limits);
        let capacity = engine.state.lock().unwrap().arrays[id].capacity();
        let error = engine
        .mutate(Mutation::ExtendArray(id, vec![V::Num(2.0), V::Num(3.0)], false))
            .unwrap_err();
        assert!(error.fatal);
        let state = engine.state.lock().unwrap();
        assert_eq!(state.arrays[id].len(), 1, "{failure}");
        assert_eq!(state.arrays[id].capacity(), capacity, "{failure}");
        assert!(matches!(state.arrays[id][0], V::Num(1.0)));
    }
}
#[test]
fn push_validates_depth_from_all_retained_parents_before_appending() {
    let mut engine = engine();
    let id = array_id(engine.array(vec![V::Num(1.0)]).unwrap());
    let parent = engine.array(vec![V::Array(id)]).unwrap();
    engine.array(vec![parent]).unwrap();
    let deeper = engine.array(vec![V::Num(3.0)]).unwrap();
    engine.limits = Arc::new(Limits {
        max_depth: 4,
        ..Limits::default()
    });
    let capacity = engine.state.lock().unwrap().arrays[id].capacity();
    assert_eq!(
        engine
            .mutate(Mutation::ExtendArray(id, vec![V::Num(2.0), deeper], false))
            .unwrap_err()
            .kind,
        "limit"
    );
    let state = engine.state.lock().unwrap();
    assert_eq!(state.arrays[id].len(), 1);
    assert_eq!(state.arrays[id].capacity(), capacity);
}
#[test]
fn aliases_share_string_handle_and_empty_policy_has_zero_extra_admission() {
    static ALIASES: &[ResultAlias] = &[
        ResultAlias {
            name: "data",
            path: &["nested", "payload"],
        },
        ResultAlias {
            name: "other",
            path: &["nested", "payload"],
        },
    ];
    let mut engine = engine();
    let value = engine
        .from_json(
            &serde_json::json!({"nested":{"payload":"x".repeat(100000)}}),
            0,
        )
        .unwrap();
    let root = object_id(value.clone());
    let before = engine.state.lock().unwrap().allocated;
    engine.limits = Arc::new(Limits {
        max_data_bytes: Some(before + 2048),
        ..Limits::default()
    });
    let value = engine.result_aliases(value, ALIASES).unwrap();
    let state = engine.state.lock().unwrap();
    let V::Object(nested) = state.objects[root]["nested"] else {
        panic!()
    };
    let (V::Str(canonical), V::Str(data), V::Str(other)) = (
        &state.objects[nested]["payload"],
        &state.objects[root]["data"],
        &state.objects[root]["other"],
    ) else {
        panic!()
    };
    assert!(Arc::ptr_eq(canonical, data));
    assert!(Arc::ptr_eq(data, other));
    assert!(state.allocated - before < 2048);
    let allocated = state.allocated;
    let steps = state.steps;
    drop(state);
    engine.result_aliases(value, &[]).unwrap();
    let state = engine.state.lock().unwrap();
    assert_eq!(state.allocated, allocated);
    assert_eq!(state.steps, steps);
}
#[test]
fn alias_key_growth_is_admitted_before_insert() {
    static ALIASES: &[ResultAlias] = &[ResultAlias {
        name: "data",
        path: &["payload"],
    }];
    let mut engine = engine();
    let value = engine
        .from_json(&serde_json::json!({"payload":1}), 0)
        .unwrap();
    let root = object_id(value.clone());
    let before = engine.state.lock().unwrap().allocated;
    engine.limits = Arc::new(Limits {
        max_data_bytes: Some(before + 68),
        ..Limits::default()
    });
    assert_eq!(
        engine.result_aliases(value, ALIASES).unwrap_err().kind,
        "limit"
    );
    assert!(!engine.state.lock().unwrap().objects[root].contains_key("data"));
}
#[tokio::test]
async fn index_of_cooperative_checkpoints_observe_current_thread_cancellation() {
    let engine = engine();
    let flag = engine.external.clone();
    tokio::spawn(async move {
        tokio::task::yield_now().await;
        flag.store(true, Ordering::Relaxed);
    });
    let error = engine
        .string_index_of(&"a".repeat(50000), "b", &V::Num(0.0), false, 0)
        .await
        .unwrap_err();
    assert_eq!(error.kind, "cancelled");
}

#[test]
fn binding_rest_copy_respects_fuel_allocation_and_prototype_guards() {
    for (object, fuel_limit) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut engine = engine();
        let name = Box::new(Pattern::Name("rest".into()));
        let (pattern, source) = if object {
            let source = engine.object((0..8).map(|i| (i.to_string(), V::Null)).collect()).unwrap();
            (Pattern::ObjectRest(vec![], name), source)
        } else {
            (Pattern::ArrayRest(vec![], name), engine.array(vec![V::Null; 8]).unwrap())
        };
        let state = engine.state.lock().unwrap();
        let limits = if fuel_limit {
            Limits { max_steps: Some(state.steps + 3), ..Limits::default() }
        } else {
            Limits { max_data_bytes: Some(state.allocated + 100), ..Limits::default() }
        };
        drop(state);
        engine.limits = Arc::new(limits);
        let mut walk = binding::Walk::new(&pattern, 1);
        assert_eq!(walk.advance(&engine, 0, source, true, 0).unwrap_err().kind, "limit");
        let state = engine.state.lock().unwrap();
        assert_eq!((state.objects.len(), state.arrays.len()), if object { (1, 0) } else { (0, 1) });
    }

    let engine = engine();
    // Such a key cannot come from ordinary source; exercise the copy's own guard.
    let source = engine.object(BTreeMap::from([("__proto__".into(), V::Null)])).unwrap();
    let pattern = Pattern::ObjectRest(vec![], Box::new(Pattern::Name("rest".into())));
    let mut walk = binding::Walk::new(&pattern, 1);
    assert_eq!(walk.advance(&engine, 0, source, true, 0).unwrap_err().kind, "security");
}
