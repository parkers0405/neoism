use super::*;

// Bump when saved values or continuation semantics change incompatibly.
const LEGACY_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/1");
const FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/2");
const PENDING_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/3");
const JOB_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/4");
const REPLAY_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/5");
const REACTION_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/6");
const SELECTION_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/7");
const QUEUED_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/8");
const REGEX_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/9");
const COLLECTION_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/10");
const COLLECTION_ITERATOR_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/11");
const GENERATOR_PULL_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/12");
const ARRAY_FROM_ASYNC_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/13");
// Older readers must not silently interpret an abrupt request as next().
const GENERATOR_REQUEST_FORMAT: &str = concat!(env!("CARGO_PKG_VERSION"), "/14");
const DATE_UPDATE_SUFFIX: &str = "+date-updates";
const RNG_SUFFIX: &str = "+rng";
// Behavior revision, independent of the saved heap/continuation features.
const RAW_REASONS_SUFFIX: &str = "+raw-reasons";
// Bump when lowering changes invalidate saved source sites/continuations.
const PROGRAM_REVISION: u32 = 1;
type DateUpdates = BTreeMap<std::num::NonZeroUsize, Option<i64>>;

// Keep the serde representation of Result for settled entries in /1 and /2.
#[derive(Serialize, Deserialize)]
enum SavedPromise {
    Ok(V),
    Err(Fault),
    Pending { record: usize, handle: String },
    Native(scheduler::Work),
    Replay { record: usize },
    Queued { record: usize },
}

#[derive(Serialize, Deserialize)]
pub(super) struct SnapshotData<A, O, C, E, L, R, G, X, M, I, U, Q, B, D, H> {
    arrays: A,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    holes: sparse::Masks,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    template_sites: BTreeMap<usize,usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    integrity: integrity::Heap,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    attributes: descriptors::Heap,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    prototypes: prototype::Links,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    null_prototypes: std::collections::BTreeSet<usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    symbol_records: BTreeMap<usize,usize>,
    #[serde(default, skip_serializing_if="BTreeMap::is_empty")]
    literal_order: BTreeMap<usize,Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rng: Option<std::num::NonZeroU64>,
    objects: O,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    getters: getters::Descriptors,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    iterator_methods: BTreeMap<usize, literal_spread::ScriptSlot>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    async_iterator_methods: BTreeMap<usize, literal_spread::ScriptSlot>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    instances: classes::Instances,
    caught_errors: C,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    script_errors: Vec<script_error::Entry>,
    envs: E,
    logs: L,
    #[serde(default, skip_serializing_if = "console::Local::empty")]
    console: console::Local,
    records: R,
    promises: Vec<SavedPromise>,
    #[serde(default, skip_serializing_if = "Option::is_none", bound(deserialize = "B: Deserialize<'de>"))]
    byte_codecs: Option<B>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generators: Option<G>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    regex: Option<X>,
    #[serde(default, skip_serializing_if = "Option::is_none", bound(deserialize = "D: Deserialize<'de>"))]
    date_updates: Option<D>,
    #[serde(default, skip_serializing_if = "Option::is_none", bound(deserialize = "M: Deserialize<'de>"))]
    collections: Option<M>,
    #[serde(default, skip_serializing_if = "Option::is_none", bound(deserialize = "I: Deserialize<'de>"))]
    collection_iterators: Option<I>,
    // Orthogonal to the continuation format: absent in checkpoints without URLs.
    #[serde(default, skip_serializing_if = "Option::is_none", bound(deserialize = "U: Deserialize<'de>"))]
    urls: Option<U>,
    #[serde(default, skip_serializing_if = "Option::is_none", bound(deserialize = "Q: Deserialize<'de>"))]
    search_params: Option<Q>,
    #[serde(default, skip_serializing_if = "Option::is_none", bound(deserialize = "H: Deserialize<'de>"))]
    headers: Option<H>,
    function_ids: usize,
    steps: u64,
    yield_at: u64,
    allocated: usize,
    log_bytes: usize,
    truncated: bool,
}

type Heap = SnapshotData<
    Vec<Vec<V>>,
    Vec<BTreeMap<String, V>>,
    std::collections::BTreeSet<usize>,
    Vec<Env>,
    Vec<String>,
    Vec<CallRecord>,
    Vec<generator::Slot>,
    regex::Heap,
    collection::Heap,
    Vec<collection::Cursor>,
    web_url::Heap,
    web_url::ParamsHeap,
    byte_codec::Heap,
    DateUpdates,
    web_url::headers::Heap,
>;

#[derive(Serialize, Deserialize)]
pub(super) struct Snapshot<S = String, C = Vec<ToolDescriptor>, H = Heap> {
    format: S,
    #[serde(default)]
    pub(super) run_id: Option<uuid::Uuid>,
    code: S,
    #[serde(default)]
    program_revision: Option<u32>,
    catalog: C,
    pub(super) next: usize,
    #[serde(default)]
    pub(super) frames: Option<Vec<continuation::Frame>>,
    pub(super) limits: Limits,
    heap: H,
}

impl Snapshot {
    pub(super) fn raw_reasons(&self) -> bool {
        self.format.contains(RAW_REASONS_SUFFIX)
    }
    fn valid_integrity(&self) -> bool {
        let h = &self.heap;
        if self.format.contains("+integrity") != !h.integrity.is_empty() { return false; }
        let mut budget = h.allocated.min(self.limits.allocation_limit());
        if self.format.contains("+attrs") != !h.attributes.is_empty() || !descriptors::valid(&h.attributes,&h.objects,&mut budget) { return false; }
        h.integrity.iter().all(|(kind, entries)| !entries.is_empty() && entries.keys().all(|&id| {
            let Some(rest) = budget.checked_sub(integrity::ENTRY + kind.len()) else { return false }; budget = rest;
            match kind.as_str() {
                "object" => id < h.objects.len(), "array" => id < h.arrays.len(), "date" => id > 0 && id <= h.function_ids, "closure" => id < h.function_ids,
                "promise"|"resolve"|"reject" => id < h.promises.len(), "error" => id < h.script_errors.len(),
                "generator" => h.generators.as_ref().is_some_and(|a| id < a.len()), "cursor" => h.collection_iterators.as_ref().is_some_and(|a| id < a.len()),
                "regexp" => h.regex.as_ref().is_some_and(|a| a.contains(id)), "collection" => h.collections.as_ref().is_some_and(|a| a.contains(id)),
                "url"|"linked" => h.urls.as_ref().is_some_and(|a| a.contains(id)), "params" => h.search_params.as_ref().is_some_and(|a| a.contains(id)), "headers" => h.headers.as_ref().is_some_and(|a| a.contains(id)),
                "buffer"|"codec" => h.byte_codecs.as_ref().is_some_and(|a| a.integrity_id(id,kind == "buffer")),
                _ => id == 0 && integrity::builtin(kind),
            }
        }))
    }
    fn base_format(&self) -> &str {
        let format = self.format.strip_suffix(RNG_SUFFIX).unwrap_or(&self.format);
        let format = format.strip_suffix(DATE_UPDATE_SUFFIX).unwrap_or(format);
        let format = format.strip_suffix("+classes").unwrap_or(format);
        let format = format.strip_suffix("+errors").unwrap_or(format);
        let format = format.strip_suffix("+sparse").unwrap_or(format);
        let format = format.strip_suffix("+templates").unwrap_or(format);
        let format = format.strip_suffix("+integrity").unwrap_or(format);
        let format = format.strip_suffix("+attrs").unwrap_or(format);
        let format = format.strip_suffix("+order").unwrap_or(format);
        let format = format.strip_suffix("+symbols").unwrap_or(format);
        let format = format.strip_suffix("+proto").unwrap_or(format);
        let format = format.strip_suffix("+console").unwrap_or(format);
        format.strip_suffix(RAW_REASONS_SUFFIX).unwrap_or(format)
    }

    // The regex extension adds a heap arena but uses the same continuation and
    // promise encodings as the queued-call format.
    fn feature_format(&self) -> &str {
        if matches!(self.base_format(), REGEX_FORMAT | COLLECTION_FORMAT | COLLECTION_ITERATOR_FORMAT | GENERATOR_PULL_FORMAT | ARRAY_FROM_ASYNC_FORMAT | GENERATOR_REQUEST_FORMAT) { QUEUED_FORMAT } else { self.base_format() }
    }

    // Resume an old default-policy run under its original, narrower ceilings.
    // Never infer policy from an arbitrary snapshot or override custom limits.
    pub(super) fn retain_legacy_policy(&self, host: &mut Limits) {
        let defaults = Limits::default();
        let old = Limits {
            max_calls: 64, max_depth: 64, max_source_bytes: 64 * 1024,
            max_output_bytes: 64 * 1024, max_log_bytes: 16 * 1024,
            ..defaults.clone()
        };
        if *host == defaults && self.limits == old { *host = old; }
    }

    pub(super) fn compatible(&self, catalog: &[ToolDescriptor], limits: &Limits, body: &[Stmt], getter_defs: &[(String, Arc<Function>)], methods: &lower::MethodDefs, class_defs: &lower::ClassDefs) -> bool {
        let mut expected = limits.clone();
        expected.wall_clock = self.limits.wall_clock;
        // Pre-optional checkpoints encoded the old finite policy directly.
        expected.max_steps = limits.max_steps.or(self.limits.max_steps);
        expected.max_data_bytes = limits.max_data_bytes.or(self.limits.max_data_bytes);
        self.catalog == catalog
            && self.program_revision.is_none_or(|rev| rev == PROGRAM_REVISION)
            && self.limits == expected
            && self.valid_integrity()
            && self.format.contains("+console") == !self.heap.console.empty()
            && self.heap.console.valid(self.heap.steps, self.heap.allocated)
            && self.valid_prototypes(methods)
            && self.format.contains("+symbols") == !self.heap.symbol_records.is_empty()
            && self.heap.symbol_records.len() <= self.heap.allocated / 128
            && self.valid_symbol_records(methods)
            && self.format.contains("+order") == !self.heap.literal_order.is_empty()
            && self.valid_literal_order()
            && self.format.contains("+templates") == !self.heap.template_sites.is_empty()
            && {
                let mut ids = std::collections::BTreeSet::new();
                self.heap.template_sites.iter().all(|(at,&id)| methods.template_sites.contains(at) && id.checked_add(1).is_some_and(|raw| raw < self.heap.arrays.len() && ids.insert(id) && ids.insert(raw)))
            }
            && self.format.contains("+sparse") == !self.heap.holes.is_empty()
            && sparse::valid_heap(&self.heap.holes, &self.heap.arrays, self.heap.allocated)
            && self.format.ends_with(RNG_SUFFIX) == self.heap.rng.is_some()
            && self.format.strip_suffix(RNG_SUFFIX).unwrap_or(&self.format).ends_with(DATE_UPDATE_SUFFIX) == self.heap.date_updates.is_some()
            && self.heap.date_updates.as_ref().is_none_or(|updates| {
                matches!(self.feature_format(), REPLAY_FORMAT | REACTION_FORMAT | SELECTION_FORMAT | QUEUED_FORMAT)
                    && date::valid_updates(updates, self.heap.function_ids, self.heap.allocated)
            })
            && match self.feature_format() {
                 REPLAY_FORMAT | REACTION_FORMAT | SELECTION_FORMAT | QUEUED_FORMAT => self.run_id.is_some_and(|id| !id.is_nil())
                    && self.frames.as_ref().is_some_and(|frames| !frames.is_empty())
                    && self.limits.max_steps.is_none_or(|max| self.heap.steps <= max)
                    && self.limits.max_data_bytes.is_none_or(|max| self.heap.allocated <= max),
                FORMAT | PENDING_FORMAT | JOB_FORMAT => self.run_id.is_none()
                    && self.frames.as_ref().is_some_and(|frames| !frames.is_empty()),
                LEGACY_FORMAT => self.frames.is_none() && self.next > 0
                    && self.run_id.is_none()
                    && body.get(self.next - 1).is_some_and(is_marker),
                _ => false,
            }
            && match (&self.heap.regex, self.base_format()) {
                  (Some(regex), REGEX_FORMAT | COLLECTION_FORMAT | COLLECTION_ITERATOR_FORMAT | GENERATOR_PULL_FORMAT | ARRAY_FROM_ASYNC_FORMAT | GENERATOR_REQUEST_FORMAT) => !regex.is_empty() && regex.valid(self.heap.allocated, self.heap.arrays.len()),
                (None, REGEX_FORMAT) | (Some(_), _) => false,
                (None, _) => true,
             }
            && match (&self.heap.collections, self.base_format()) {
                  (Some(heap), COLLECTION_FORMAT | COLLECTION_ITERATOR_FORMAT | GENERATOR_PULL_FORMAT | ARRAY_FROM_ASYNC_FORMAT | GENERATOR_REQUEST_FORMAT) => !heap.is_empty() && heap.valid(
                    self.heap.allocated, &self.heap.arrays, &self.heap.objects,
                     &self.heap.envs, self.heap.regex.as_ref(), self.limits.max_depth,
                     self.heap.collection_iterators.as_deref().unwrap_or_default(), &self.heap.script_errors,
                 ),
                 (None, COLLECTION_FORMAT) | (Some(_), _) => false,
                 (None, _) => true,
             }
            && match (&self.heap.collection_iterators, self.base_format()) {
                  (Some(iterators), COLLECTION_ITERATOR_FORMAT | GENERATOR_PULL_FORMAT | ARRAY_FROM_ASYNC_FORMAT | GENERATOR_REQUEST_FORMAT) => !iterators.is_empty()
                    && collection::valid_cursors(iterators, self.heap.collections.as_ref(), self.heap.byte_codecs.as_ref(), self.heap.regex.as_ref(), self.heap.arrays.len(), self.heap.steps, self.heap.allocated),
                (None, COLLECTION_ITERATOR_FORMAT) | (Some(_), _) => false,
                (None, _) => true,
            }
            && self.heap.generators.as_ref().is_none_or(|slots| {
                matches!(self.feature_format(), REPLAY_FORMAT | REACTION_FORMAT | SELECTION_FORMAT | QUEUED_FORMAT)
                      && generator::valid_slots(slots, &self.heap.envs, &self.heap.arrays, self.heap.objects.len(),
                          self.heap.collection_iterators.as_deref().unwrap_or_default(), self.heap.allocated, self.heap.steps,
                          &methods.callbacks, self.heap.function_ids,
                         |value| self.valid_job_value(value, self.limits.value_depth()))
            })
            && self.valid_urls()
            && self.format.contains("+errors") == !self.heap.script_errors.is_empty()
            && self.valid_script_errors()
            && self.format.contains("+classes") == !class_defs.is_empty()
            && self.valid_classes(class_defs)
            && self.valid_getters(getter_defs, &methods.dynamic_accessors)
            && self.heap.iterator_methods.len() + self.heap.async_iterator_methods.len() <= self.heap.allocated / 128
            && self.heap.iterator_methods.iter().chain(&self.heap.async_iterator_methods).all(|(id, slot)| *id < self.heap.objects.len() && !self.heap.caught_errors.contains(id) && !self.heap.getters.contains_key(id) && slot.valid(&methods.slots, self.heap.envs.len(), self.heap.function_ids))
            && self.valid_promises(catalog, body, methods)
    }

    fn valid_prototypes(&self, methods: &lower::MethodDefs) -> bool {
        let h = &self.heap;
        if self.format.contains("+proto") != (!h.prototypes.is_empty() || !h.null_prototypes.is_empty()) || h.prototypes.len().saturating_add(h.null_prototypes.len()) > h.allocated / 128 { return false; }
        if !h.null_prototypes.iter().all(|i| *i<h.objects.len() && !h.prototypes.contains_key(i) && !h.instances.contains_key(i) && !h.caught_errors.contains(i)) {return false;}
        if h.prototypes.is_empty() { return true; }
        let mut parents = std::collections::BTreeSet::new();
        let private: std::collections::BTreeSet<_> = h.envs.iter().flat_map(|e| &e.vars).filter_map(|(k,(v,_))| match v {
            V::Object(id) | V::GetterRecord(id) if k.starts_with("#holder:") || k.starts_with("#static:") => Some(*id), _ => None,
        }).collect();
        for (&child,&parent) in &h.prototypes {
            // Object.create allocates after its argument; strict age orders the graph.
            if private.contains(&child) || private.contains(&parent) && !h.instances.contains_key(&child) { return false; }
            if parent >= child || child >= h.objects.len() || h.instances.contains_key(&parent) || [parent,child].iter().any(|i| h.caught_errors.contains(i)) || h.getters.contains_key(&child) || h.iterator_methods.contains_key(&child) || h.async_iterator_methods.contains_key(&child) { return false; }
            if prototype::chain(&h.prototypes,child).take(self.limits.max_depth).last().is_none_or(|i| h.prototypes.contains_key(&i)) { return false; }
            parents.insert(parent);
        }
        let allowed: std::collections::BTreeSet<_> = methods.callbacks.values().filter_map(|f| bounded_json(f,MAX_CHECKPOINT_BYTES).ok()).collect();
        parents.into_iter().all(|i| h.objects[i].iter().all(|(k,v)| !blocked(k) && match v {
            V::Tool(_) | V::ToolNamespace(_) | V::Builtin(_) | V::Method(..) | V::Resolver {..} => false,
            V::Function(f,e,n) => *e < h.envs.len() && *n < h.function_ids && (h.getters.get(&i).is_some_and(|g| g.contains(k)) || bounded_json(f,MAX_CHECKPOINT_BYTES).is_ok_and(|b| allowed.contains(&b))),
            V::SetterSlot {..} => h.getters.get(&i).is_some_and(|g| g.contains(k)),
            _ => self.valid_job_value(v,self.limits.max_depth),
        }))
    }

    fn valid_literal_order(&self)->bool {
        let mut budget=self.heap.allocated;
        self.heap.literal_order.iter().all(|(id,keys)|{
            let Some(left)=budget.checked_sub(128) else{return false};budget=left;
            self.heap.objects.get(*id).is_some_and(|fields|keys.len()==fields.len() && keys.iter().all(|k|{
                let Some(left)=budget.checked_sub(64+k.len()) else{return false};budget=left;fields.contains_key(k) && !blocked(k)
            }) && keys.iter().collect::<std::collections::BTreeSet<_>>().len()==keys.len())
        })
    }
    fn valid_symbol_records(&self, methods:&lower::MethodDefs)->bool {
        let h=&self.heap;
        if h.symbol_records.is_empty(){return true;}
        let mut private=std::collections::BTreeSet::new();
        let functions:std::collections::BTreeSet<_>=methods.callbacks.values().filter_map(|f|bounded_json(f,MAX_CHECKPOINT_BYTES).ok()).collect();
        h.symbol_records.iter().all(|(&owner,&store)| {
            owner < store && private.insert(store) && h.getters.contains_key(&owner) && h.literal_order.contains_key(&store)
                && !h.symbol_records.contains_key(&store) && !h.prototypes.contains_key(&store)
                && !h.instances.contains_key(&store) && !h.caught_errors.contains(&owner) && !h.caught_errors.contains(&store)
                && h.objects.get(store).is_some_and(|fields| !fields.is_empty() && fields.iter().all(|(k,v)| {
                    getters::SYMBOLS.iter().any(|s|getters::symbol_name(*s)==k) && (h.getters.get(&store).is_some_and(|g|g.contains(k))
                        || getters::symbol_data(v) && self.valid_job_value(v,self.limits.max_depth) && match v {
                            V::Function(f,..)=>bounded_json(f,MAX_CHECKPOINT_BYTES).is_ok_and(|b|functions.contains(&b)), _=>true
                        })
                }))
        })
    }

    fn valid_classes(&self, defs: &lower::ClassDefs) -> bool {
        let h = &self.heap;
        if h.instances.len() > h.allocated / 128 { return false; }
        let needs_seed = defs.values().any(|class|class.parent.is_some());
        let mut declarations = std::collections::BTreeSet::new();
        let mut static_objects = std::collections::BTreeSet::new();
        let known_keys:std::collections::BTreeSet<_>=defs.values().flat_map(|c|c.keys.iter()).collect();
        let mut anchors = std::collections::BTreeSet::new();
        for (env, scope) in h.envs.iter().enumerate() {
            if scope.vars.contains_key("#cell") || scope.vars.contains_key("#super") {
                let Some((V::Function(f,home,id),true))=scope.vars.get("#super")else{return false;};
                let Some(site)=f.body.first().map(|s|s.at)else{return false;};let Some(class)=defs.get(&site)else{return false;};
                let Some(S::Bind(decls))=class.init.body.first().map(|s|&s.kind)else{return false;};
                let Some((_,_,Some(Expr{kind:E::Function(expected),..})))=decls.iter().find(|(n,_,_)|n=="#super")else{return false;};
                let Some(captured)=scope.parent.and_then(|p|h.envs.get(p))else{return false;};
                if *home!=env||*id>=h.function_ids||!captured.vars.contains_key(&format!("#decl:{site}"))||!matches!(scope.vars.get("#cell"),Some((_,false)))||!matches!(scope.vars.get("#seed"),Some((V::Object(id),_)) if h.instances.contains_key(id))||!bounded_json(expected,MAX_CHECKPOINT_BYTES).ok().is_some_and(|b|bounded_json(f,b.len())==Ok(b)){return false;}
            }
            // A counterfeit private helper in an intervening scope would shadow
            // the checked declaration even though the instance link itself is valid.
            for key in scope.vars.keys() {
                if key.starts_with("#key:") && (!known_keys.contains(key) || !matches!(scope.vars.get(key),Some((V::Str(s),true)) if !blocked(s))){return false;}
                if let Some(raw) = key.strip_prefix("#parent:").or_else(||key.strip_prefix("#init:")).or_else(||key.strip_prefix("#fields:")) {
                    let Some((site,class)) = raw.parse::<usize>().ok().and_then(|s|defs.get(&s).map(|c|(s,c))) else { return false; };
                    if !scope.vars.contains_key(&format!("#decl:{site}")) || (key.starts_with("#parent:") && class.parent.is_none()) { return false; }
                }
            }
            for (marker, value) in scope.vars.range("#decl:".to_owned()..).take_while(|(k,_)| k.starts_with("#decl:")) {
                let Some(site) = marker[6..].parse::<usize>().ok() else { return false; };
                let Some(class) = defs.get(&site) else { return false; };
                if !matches!((value, scope.vars.get(&format!("#class:{}",class.name))), ((V::Function(_,e,n),true),Some((V::Function(_,ee,nn),true))) if e==ee && n==nn && *e==env) { return false; }
                declarations.insert((site,env));
            }
            if scope.vars.keys().filter(|k| k.starts_with("#new:")).count() != scope.vars.keys().filter(|k| k.starts_with("#decl:")).count() { return false; }
            if let Some(anchor) = scope.vars.get("#instance") {
                let (V::Object(id), true) = anchor else { return false; };
                if h.instances.get(id).is_none_or(|(_, env)| Some(*env) != scope.parent) || !anchors.insert(*id)
                    || !matches!(scope.vars.get("#receiver"), Some((V::Object(n), true)) if n == id) { return false; }
            }
        }
        if anchors.len() != h.instances.len() { return false; }
        if !h.instances.iter().all(|(id, link)| *id < h.objects.len() && !h.getters.contains_key(id) && !h.caught_errors.contains(id) && declarations.contains(link) && if defs[&link.0].accessors.is_empty(){!h.prototypes.contains_key(id)}else{matches!(h.envs[link.1].vars.get(&format!("#holder:{}",link.0)),Some((V::GetterRecord(holder),true)) if h.prototypes.get(id)==Some(holder))}) { return false; }
        declarations.iter().all(|(site, env)| {
            let class = &defs[site];
            let scope = &h.envs[*env];
            let eq = |a: &Arc<Function>, b: &Arc<Function>| bounded_json(a, MAX_CHECKPOINT_BYTES).ok().zip(bounded_json(b, MAX_CHECKPOINT_BYTES).ok()).is_some_and(|(a,b)| a==b);
            if let Some(parent) = class.parent {
                let Some((V::Function(f, home, n), true)) = scope.vars.get(&format!("#parent:{site}")) else { return false; };
                if !declarations.contains(&(parent,*home)) || !eq(f,&defs[&parent].marker) { return false; }
                // Match the nearest lexical binding, not another execution of the same class site.
                let mut cursor = *env;
                let key = format!("#decl:{parent}");
                loop {
                    let Some(outer) = h.envs.get(cursor) else { return false; };
                    if let Some(value) = outer.vars.get(&key) {
                        if cursor != *home || !matches!(value,(V::Function(_,e,id),true) if e==home && id==n) { return false; }
                        break;
                    }
                    let Some(next) = outer.parent.filter(|p| *p < cursor) else { return false; };
                    cursor = next;
                }
            }
            for (slot, expected) in [(format!("#decl:{site}"), &class.marker), (format!("#new:{}", class.name), &class.factory), (format!("#class:{}", class.name), &class.marker), (format!("#init:{site}"), &class.init), (format!("#fields:{site}"), &class.fields)] {
                // Base-only checkpoints from before seeded super construction have neither helper.
                if !needs_seed && (slot.starts_with("#init:") || slot.starts_with("#fields:")) && !scope.vars.contains_key(&format!("#init:{site}")) && !scope.vars.contains_key(&format!("#fields:{site}")) { continue; }
                if !matches!(scope.vars.get(&slot), Some((V::Function(f, captured, n), true)) if captured == env && *n < h.function_ids && eq(f, expected)) { return false; }
            }
            if class.static_storage {
                let Some((V::Object(id)|V::GetterRecord(id),true))=scope.vars.get(&format!("#static:{site}"))else{return false;};
                if *id>=h.objects.len()||h.instances.contains_key(id)||h.caught_errors.contains(id)||h.prototypes.contains_key(id)||!static_objects.insert(*id){return false;}
                if !classes::valid_holder(class,*env,&h.envs,&h.objects[*id],true,h.function_ids){return false;}
            }
            if !class.keys.iter().all(|k|matches!(scope.vars.get(k),Some((V::Str(key),true)) if !blocked(key))){return false;}
            if !class.accessors.is_empty(){
                let Some((V::GetterRecord(holder),true))=scope.vars.get(&format!("#holder:{site}"))else{return false;};
                let Some(obj)=h.objects.get(*holder)else{return false;};
                if h.prototypes.contains_key(holder)||!static_objects.insert(*holder)||!classes::valid_holder(class,*env,&h.envs,obj,false,h.function_ids){return false;}
            }
            class.methods.values().chain(class.static_methods.values()).all(|(slot, expected)| {
                matches!(scope.vars.get(slot), Some((V::Function(f, captured, n), true)) if *n < h.function_ids
                    && h.envs.get(*captured).is_some_and(|e| e.parent == Some(*env) && matches!(e.vars.get("#receiver"), Some((V::Undefined, true))))
                    && eq(f, expected))
            })
        })
    }

    fn valid_getters(&self, definitions: &[(String, Arc<Function>)], dynamic: &[Arc<Function>]) -> bool {
        let h = &self.heap;
        if h.getters.is_empty() { return true; }
        // Compare executable descriptors to the independently parsed source, not
        // just a callable tag in the snapshot. Index once for repeated literals.
        let mut allowed = std::collections::BTreeSet::new();
        let mut computed = std::collections::BTreeSet::new();
        for function in dynamic {
            let Ok(body) = bounded_json(function, MAX_CHECKPOINT_BYTES) else { return false; };
            computed.insert(body);
        }
        for (name, function) in definitions {
            let Ok(body) = bounded_json(function, MAX_CHECKPOINT_BYTES) else { return false; };
            allowed.insert((name.as_str(), body));
        }
        let mut budget = h.allocated.min(self.limits.allocation_limit());
        h.getters.iter().all(|(id, keys)| {
            let Some(object) = h.objects.get(*id) else { return false; };
            !h.caught_errors.contains(id) && keys.iter().all(|key| {
                let Some(left) = budget.checked_sub(128usize.saturating_add(key.len())) else { return false; };
                budget = left;
                let Some(slot) = object.get(key) else { return false; };
                let valid = |write| getters::callback(slot,write).is_some_and(|(f,env,n)| env < h.envs.len() && n < h.function_ids
                    && bounded_json(f, MAX_CHECKPOINT_BYTES).is_ok_and(|body| computed.contains(&body) || allowed.contains(&(key.as_str(), body))));
                !blocked(key) && match slot {
                    V::SetterSlot { get, set } => valid(true) && get.as_ref().is_none_or(|g| g.1 == set.1 && g.2 != set.2 && valid(false)),
                    _ => valid(false),
                }
            }) // Reflected getter functions may also be stored as ordinary data.
        })
    }

    fn valid_script_errors(&self) -> bool {
        if self.heap.script_errors.is_empty() { return true; }
        let h = &self.heap;
        // With collections the shared DAG walk has already visited every error.
        if h.collections.is_none() && !collection::Heap::default().valid(h.allocated, &h.arrays, &h.objects,
            &h.envs, h.regex.as_ref(), self.limits.max_depth, h.collection_iterators.as_deref().unwrap_or_default(), &h.script_errors) { return false; }
        let mut budget = self.heap.allocated.min(self.limits.allocation_limit());
        self.heap.script_errors.iter().all(|e| {
            let Some(left) = budget.checked_sub(256usize.saturating_add(e.message.as_ref().map_or(0, |s| s.len()))) else { return false; };
            budget = left;
            crate::members::error_constructor(&e.name) && (e.name == "AggregateError") == e.errors.is_some()
                && e.errors.is_none_or(|id| id < self.heap.arrays.len())
                && e.cause.as_ref().is_none_or(|v| !matches!(v, V::SetterSlot { .. }) && self.valid_job_value(v, self.limits.value_depth()))
        })
    }

    fn valid_urls(&self) -> bool {
        let heap = &self.heap;
        let urls = heap.urls.as_ref();
        if urls.is_some_and(|urls| !urls.valid(heap.allocated)) {
            return false;
        }
        let valid = |mut value: &V| {
            while let V::Method(receiver, name) = value {
                if matches!(receiver.as_ref(), V::Url(_)) && !crate::members::url_method(name) {
                    return false;
                }
                value = receiver;
            }
            !matches!(value, V::GetterRecord(id) if !heap.getters.contains_key(id))
                && !matches!(value, V::Object(id) if heap.getters.contains_key(id))
                && !matches!(value, V::Url(id) if !urls.is_some_and(|urls| urls.contains(*id)))
        };
        heap.envs.iter().flat_map(|env| env.vars.values()).all(|(value, _)| valid(value))
            && heap.arrays.iter().flatten().all(valid)
            && heap.objects.iter().flat_map(|object| object.values()).all(valid)
            && heap.promises.iter().all(|promise| !matches!(promise, SavedPromise::Ok(value) if !valid(value)))
            && heap.collections.as_ref().is_none_or(|collections| collections.valid_entries(|v| valid(v) && self.valid_job_value(v, self.limits.value_depth())))
    }

    fn valid_promises(&self, catalog: &[ToolDescriptor], body: &[Stmt], methods: &lower::MethodDefs) -> bool {
        let format = self.feature_format();
        let mut pending = std::collections::BTreeSet::new();
        let mut native = 0usize;
        let mut owners = 0;
        let mut from_async = false;
        let mut explicit_request = false;
        let mut from_async_pulls = std::collections::BTreeSet::new();
        let mut pull_tails = BTreeMap::new();
        let (arrays, objects) = (self.heap.arrays.len(), self.heap.objects.len());
        let slots = self.heap.generators.as_deref().unwrap_or_default();
        let mut pull_owners = continuation::PullOwners {
            methods, symbols: &self.heap.symbol_records, iterator_methods: &self.heap.iterator_methods,
            async_iterator_methods: &self.heap.async_iterator_methods,
            heap: continuation::PullHeap { slots, arrays, promises: self.heap.promises.len(),
                iterators: self.heap.collection_iterators.as_deref().unwrap_or_default(),
                allocated: self.heap.allocated, steps: self.heap.steps, max_depth: self.limits.max_depth.min(NATIVE_DEPTH) },
            envs: self.heap.envs.len(), function_ids: self.heap.function_ids,
             arrays: &self.heap.arrays, objects: &self.heap.objects, claimed: Default::default(), async_pulls: Default::default(), collection_waits: Default::default(),
            regex: self.heap.regex.as_ref(),
            getter_keys: &self.heap.getters, scopes: &self.heap.envs,
            prototypes: &self.heap.prototypes,
            valid_value: &|value| self.valid_job_value(value, self.limits.value_depth()),
        };
        if !self.frames.as_ref().is_none_or(|frames| pull_owners.frames(body, frames)) {
            return false;
        }
        for (id, promise) in self.heap.promises.iter().enumerate() {
            let record = match promise {
                SavedPromise::Err(error) if !error.valid_payload(arrays, objects) => return false,
                SavedPromise::Pending { record, handle } => {
                    if !matches!(format, PENDING_FORMAT | JOB_FORMAT | REPLAY_FORMAT | REACTION_FORMAT | SELECTION_FORMAT | QUEUED_FORMAT)
                        || !PendingHostCall::valid_handle(handle)
                    {
                        return false;
                    }
                    Some(*record)
                }
                SavedPromise::Replay { record } => {
                    if !matches!(format, REPLAY_FORMAT | REACTION_FORMAT | SELECTION_FORMAT | QUEUED_FORMAT) {
                        return false;
                    }
                    Some(*record)
                }
                SavedPromise::Queued { record } => {
                    if format != QUEUED_FORMAT {
                        return false;
                    }
                    Some(*record)
                }
                _ => None,
            };
            if let Some(slot) = record {
                if !pending.insert(slot) || !self.heap.records.get(slot).is_some_and(|record| {
                    record.status == "running" && record.error.is_none()
                        && record.id == format!("call_{}", slot + 1)
                        && catalog.iter().any(|tool| tool.path == record.path)
                }) {
                    return false;
                }
            }
            if let SavedPromise::Native(work) = promise {
                if !matches!(format, JOB_FORMAT | REPLAY_FORMAT | REACTION_FORMAT | SELECTION_FORMAT | QUEUED_FORMAT) {
                    return false;
                }
                let max_depth = self.limits.max_depth.min(NATIVE_DEPTH);
                let valid = match work {
                     scheduler::Work::Reaction { depth, phase } => {
                        matches!(format, REACTION_FORMAT | SELECTION_FORMAT | QUEUED_FORMAT)
                            && *depth < max_depth && phase.valid(id, self.heap.promises.len(), max_depth, arrays, objects)
                            && match phase {
                                scheduler::ReactionPhase::Running { state, .. } => pull_owners.call(state),
                                _ => true,
                            }
                     }
                     scheduler::Work::Branch { function, frames, .. } => pull_owners.frames(&function.body, frames),
                     scheduler::Work::Select { depth, selection } => matches!(format, SELECTION_FORMAT | QUEUED_FORMAT)
                         && *depth < max_depth && selection.valid(id, self.limits.allocation_limit(), arrays, objects),
                       scheduler::Work::OpenResolver => format == QUEUED_FORMAT,
                       scheduler::Work::OpenThenableResolver { root, depth } => format == QUEUED_FORMAT
                           && *root <= id && *depth < max_depth.saturating_sub(1) && self.heap.promises.get(id + 1).is_some_and(|job| {
                               matches!(job, SavedPromise::Native(scheduler::Work::Thenable { target, depth: job_depth, .. })
                                   if *target == id && job_depth == depth) || matches!(job, SavedPromise::Ok(V::Undefined))
                           }),
                       scheduler::Work::Thenable { target, depth, phase } => {
                           use scheduler::ThenablePhase;
                           let Some(result) = self.heap.promises.get(*target) else { return false; };
                            let open = matches!(result, SavedPromise::Native(scheduler::Work::OpenThenableResolver { depth: resolver_depth, .. })
                                if resolver_depth == depth);
                            let receiver_valid = |receiver: &V| scheduler::valid_thenable_receiver(receiver) && self.valid_job_value(receiver, max_depth);
                            let stop_valid = |stop: &scheduler::Stop, site_depth: usize| site_depth < max_depth && match stop {
                                scheduler::Stop::Explicit | scheduler::Stop::Parked => true,
                                scheduler::Stop::Wait(V::Promise(slot), depth) => *slot < self.heap.promises.len() && *depth < max_depth,
                                _ => false,
                            };
                           format == QUEUED_FORMAT && target.checked_add(1) == Some(id) && *depth < max_depth.saturating_sub(1)
                               && match phase {
                                    ThenablePhase::Queued(callback) => open && matches!(callback, V::Function(f, ..) if !f.asynchronous && !f.generator)
                                        && self.valid_job_value(callback, max_depth),
                                    ThenablePhase::Callback { receiver, callback } => open && receiver_valid(receiver)
                                        && matches!(callback, V::Function(..)) && self.valid_job_value(callback, max_depth),
                                    ThenablePhase::Getter { receiver, getter } => open && receiver_valid(receiver)
                                        && scheduler::valid_thenable_getter(getter) && self.valid_job_value(getter, max_depth),
                                    ThenablePhase::Reading { receiver, getter, state, site_depth, stop, .. } => open
                                        && receiver_valid(receiver) && stop_valid(stop, *site_depth)
                                        && self.valid_job_value(getter, max_depth)
                                        && pull_owners.thenable_getter(state, receiver, getter, &self.heap.envs),
                                   ThenablePhase::Running { state, site_depth, stop, .. } => {
                                       (open || matches!(result, SavedPromise::Ok(_) | SavedPromise::Err(_)
                                           | SavedPromise::Native(scheduler::Work::Adopt(..))))
                                            && stop_valid(stop, *site_depth)
                                           && pull_owners.thenable_call(state)
                                   }
                               }
                       }
                        scheduler::Work::GeneratorPull { generator, previous, depth, active, request, .. } => {
                           use generator::Request;
                          let Some(slot) = self.heap.generators.as_ref().and_then(|slots| slots.get(*generator)) else {
                              return false;
                          };
                           let prior = pull_tails.insert(*generator, id);
                           let valid_return_input = |input: usize| {
                               if input < id { return true; }
                               if input == id { return false; }
                               let Some(result) = self.heap.promises.get(input) else { return false; };
                               match self.heap.promises.get(input + 1) {
                                   Some(SavedPromise::Native(scheduler::Work::Thenable { target, depth: job_depth, .. }))
                                       if *target == input && job_depth == depth => match result {
                                           SavedPromise::Native(scheduler::Work::OpenThenableResolver { root, depth: resolver_depth }) =>
                                               *root == id && resolver_depth == depth,
                                           SavedPromise::Ok(_) | SavedPromise::Err(_) | SavedPromise::Native(scheduler::Work::Adopt(..)) => true,
                                           _ => false,
                                       },
                                   Some(SavedPromise::Ok(V::Undefined)) => matches!(result,
                                       SavedPromise::Ok(_) | SavedPromise::Err(_) | SavedPromise::Native(scheduler::Work::Adopt(..)))
                                       || matches!(result, SavedPromise::Native(scheduler::Work::OpenThenableResolver { root, depth: resolver_depth })
                                           if *root == id && resolver_depth == depth),
                                   _ => false,
                               }
                           };
                           explicit_request |= !request.is_default_next();
                            matches!(self.base_format(), GENERATOR_PULL_FORMAT | ARRAY_FROM_ASYNC_FORMAT | GENERATOR_REQUEST_FORMAT)
                                && slot.is_async() && *depth < max_depth
                               && match request {
                                    Request::Next => true,
                                    Request::NextValue(value) => active.is_none() && !matches!(value, V::Undefined)
                                        && self.valid_job_value_before(value, max_depth, id),
                                   Request::Return(value) | Request::Throw(value) => active.is_none()
                                       && !matches!(value, V::Promise(input) if *input >= id)
                                       && self.valid_job_value(value, max_depth),
                                     Request::AwaitReturn(input) => valid_return_input(*input) && active.is_none() && prior.is_none()
                                        && matches!(slot, generator::Slot::AsyncDone),
                                       Request::AwaitInjectedReturn(input) => valid_return_input(*input) && active.is_none() && prior.is_none()
                                           && slot.return_needs_injection(),
                               }
                              && match (prior, previous) {
                                  (Some(prior), Some(previous)) => prior == *previous,
                                  (None, Some(previous)) => *previous < id && matches!(
                                      self.heap.promises[*previous], SavedPromise::Ok(V::Object(_)) | SavedPromise::Err(_)),
                                  (None, None) => true,
                                  _ => false,
                              }
                              && match (prior, active, slot) {
                                   (None, Some(active), generator::Slot::AsyncBusy(cursor)) => {
                                        cursor.loop_close_origin.is_none() && active.valid(cursor, *depth, &pull_owners.heap)
                                            && pull_owners.claimed.insert(*generator)
                                             && !matches!(active.phase, continuation::AsyncPullPhase::AsyncDelegate(slot)
                                                  | continuation::AsyncPullPhase::AsyncDelegateReturn(slot)
                                                  | continuation::AsyncPullPhase::GeneratorItemPull(slot)
                                                  | continuation::AsyncPullPhase::GeneratorItemClose(slot) if slot <= id)
                                             && pull_owners.claim_delegate(*generator, Some(id), cursor, active.index, &active.phase, *depth)
                                           && match &active.phase {
                                                continuation::AsyncPullPhase::Statement(frames) => pull_owners.producer(cursor, active.index, frames),
                                               _ => true,
                                           }
                                  }
                                  (None, None, generator::Slot::AsyncBusy(_)) => false,
                                  (_, None, _) => true,
                                  _ => false,
                              }
                      }
                      scheduler::Work::ArrayFromAsync(job) => {
                          from_async = true;
                            matches!(self.base_format(), ARRAY_FROM_ASYNC_FORMAT | GENERATOR_REQUEST_FORMAT)
                              && job.valid(id, self.heap.promises.len(), max_depth, self.heap.allocated, slots,
                                  |value| self.valid_job_value(value, max_depth))
                              && job.pending_pull().is_none_or(|(generator, slot, depth)| {
                                  from_async_pulls.insert(slot) && match &self.heap.promises[slot] {
                                        SavedPromise::Native(scheduler::Work::GeneratorPull { generator: source, depth: pull_depth, request, delegate_owner: None, .. }) =>
                                             *source == generator && *pull_depth == depth && request.is_default_next(),
                                      // The pull can settle on a scheduler turn before the collector runs.
                                      SavedPromise::Ok(V::Object(object)) => self.heap.objects.get(*object)
                                          .and_then(array_from_async::pull_record)
                                          .is_some_and(|(value, _)| !matches!(value, V::Promise(_)) && self.valid_job_value(value, max_depth)),
                                      SavedPromise::Err(_) => true,
                                      _ => false,
                                  }
                              })
                              && job.call_state().is_none_or(|state| pull_owners.call(state))
                      }
                      scheduler::Work::Adopt(V::Promise(slot), depth) => *slot < self.heap.promises.len() && *depth < max_depth,
                     scheduler::Work::Adopt(..) => false,
                    _ => true,
                };
                if !valid {
                    return false;
                }
                native += 1;
                owners += usize::from(work.owner_site().is_some());
                if owners > 1 {
                    return false;
                }
            }
        }
        (self.base_format() != GENERATOR_PULL_FORMAT || !pull_tails.is_empty())
            && (self.base_format() != ARRAY_FROM_ASYNC_FORMAT || from_async)
            && (self.base_format() == GENERATOR_REQUEST_FORMAT) == explicit_request
            && pull_owners.async_pulls.iter().all(|(&slot, &(owner, child, depth, returning))| {
                !from_async_pulls.contains(&slot) && match self.heap.promises.get(slot) {
                    Some(SavedPromise::Native(scheduler::Work::GeneratorPull { generator, depth: pull_depth, delegate_owner, request, active, .. })) =>
                        *generator == child && *pull_depth == depth && *delegate_owner == Some(owner)
                            && if active.is_some() { request.is_default_next() }
                            else if returning { matches!(request, generator::Request::Return(_) | generator::Request::AwaitReturn(_) | generator::Request::AwaitInjectedReturn(_)) }
                            else { matches!(request, generator::Request::Next | generator::Request::NextValue(_) | generator::Request::Throw(_)) },
                    Some(SavedPromise::Ok(V::Object(object))) => self.heap.objects.get(*object)
                        .and_then(array_from_async::pull_record).is_some_and(|(value, _)| !matches!(value, V::Promise(_))
                            && self.valid_job_value(value, self.limits.value_depth())),
                    Some(SavedPromise::Err(_)) => true,
                    _ => false,
                }
            })
            && self.heap.promises.iter().enumerate().all(|(id, promise)| {
                !matches!(promise, SavedPromise::Native(scheduler::Work::GeneratorPull { delegate_owner: Some(_), .. }))
                    || pull_owners.async_pulls.contains_key(&id)
            })
            && pull_owners.heap.iterators.iter().map(|cursor| cursor.delegate_waits.len()).sum::<usize>() == pull_owners.collection_waits.len()
            && pull_owners.collection_waits.len() <= self.heap.allocated / 128
            && slots.iter().enumerate().all(|(id, slot)| !matches!(slot, generator::Slot::AsyncBusy(_)) || pull_owners.claimed.contains(&id))
            && (!matches!(format, PENDING_FORMAT | JOB_FORMAT | REPLAY_FORMAT | REACTION_FORMAT | SELECTION_FORMAT | QUEUED_FORMAT)
            || ((format != JOB_FORMAT || native > 0)
            && (format != PENDING_FORMAT || !pending.is_empty())
            && self.heap.promises.len() <= self.heap.allocated / PROMISE_BYTES
            && native.saturating_add(pending.len()) <= MAX_PENDING_PROMISES
            && self.heap.records.len() <= self.limits.max_calls
            && self.heap.records.iter().enumerate().all(|(id, record)| {
                (record.status == "running") == pending.contains(&id)
            })))
    }

    fn valid_job_value(&self, value: &V, max_depth: usize) -> bool {
        self.valid_job_value_before(value, max_depth, self.heap.promises.len())
    }

    fn valid_job_value_before(&self, mut value: &V, max_depth: usize, promise_bound: usize) -> bool {
        let h = &self.heap;
        for _ in 0..max_depth {
            match value {
                V::Method(receiver, name) if matches!(receiver.as_ref(), V::CollectionIterator(_)) && !matches!(name.as_str(),"next" | realm_surface::SELF) => return false,
                V::Method(receiver, name) if matches!(receiver.as_ref(), V::Url(_)) && !crate::members::url_method(name) => return false,
                V::Method(receiver, name) if !blocked(name) => value = receiver,
                V::Method(..) => return false,
                V::Array(id) => return *id < h.arrays.len(),
                V::Object(id) => return *id < h.objects.len() && !h.getters.contains_key(id),
                V::GetterRecord(id) => return h.getters.contains_key(id),
                V::Promise(id) | V::Resolver { slot: id, .. } => return *id < promise_bound,
                V::Generator(id) => return h.generators.as_ref().is_some_and(|slots| *id < slots.len()),
                V::RegExp(id) => return h.regex.as_ref().is_some_and(|heap| heap.contains(*id)),
                V::Date(date) => return date.valid_identity(h.function_ids),
                V::Url(id) => return h.urls.as_ref().is_some_and(|urls| urls.contains(*id)),
                V::Collection(id) => return h.collections.as_ref().is_some_and(|heap| heap.contains(*id)),
                V::CollectionIterator(id) => return h.collection_iterators.as_ref().is_some_and(|slots| *id < slots.len()),
                V::Function(_, env, id) => return *env < h.envs.len() && *id < h.function_ids,
                V::Tool(path) => return self.catalog.iter().any(|tool| &tool.path == path),
                _ => return true,
            }
        }
        false
    }

    pub(super) fn restore(self) -> (State, Vec<(usize, PromiseSender)>) {
        let h = self.heap;
        let mut pending_host_calls = BTreeMap::new();
        let mut jobs = BTreeMap::new();
        let mut generator_pull_tails = BTreeMap::new();
        let mut host_workers = Vec::new();
        let promises = h.promises.into_iter().enumerate().map(|(id, promise)| {
            let outcome = match promise {
                SavedPromise::Ok(value) => Ok(value),
                SavedPromise::Err(error) => Err(error),
                SavedPromise::Pending { record, handle } => {
                    let (tx, rx) = promise_channel();
                    pending_host_calls.insert(id, PendingHostCall::Observe { record, handle });
                    host_workers.push((id, tx));
                    return rx;
                }
                SavedPromise::Replay { record } => {
                    let (tx, rx) = promise_channel();
                    pending_host_calls.insert(id, PendingHostCall::Replay { record });
                    host_workers.push((id, tx));
                    return rx;
                }
                SavedPromise::Queued { record } => {
                    let (tx, rx) = promise_channel();
                    pending_host_calls.insert(id, PendingHostCall::Queued { record });
                    host_workers.push((id, tx));
                    return rx;
                }
                SavedPromise::Native(work) => {
                    let (tx, rx) = promise_channel();
                    if let scheduler::Work::GeneratorPull { generator, .. } = &work {
                        generator_pull_tails.insert(*generator, id);
                    }
                    jobs.insert(id, scheduler::Job { work, tx });
                    return rx;
                }
            };
            futures::future::ready(outcome).boxed().shared()
        }).collect();
        (State {
            fatal: None,
            function_ids: h.function_ids,
            byte_codecs: h.byte_codecs.unwrap_or_default(),
            arrays: h.arrays,
            holes: h.holes,
            template_sites: h.template_sites,
            integrity: h.integrity,
            attributes: h.attributes,
            prototypes: h.prototypes,
            null_prototypes: h.null_prototypes,
            caught_errors: h.caught_errors,
            script_errors: h.script_errors,
            objects: h.objects,
            getters: h.getters,
            iterator_methods: h.iterator_methods,
            symbol_records: h.symbol_records,
            literal_order: h.literal_order,
            async_iterator_methods: h.async_iterator_methods,
            instances: h.instances,
            envs: h.envs,
            steps: h.steps,
            yield_at: h.steps.saturating_add(128),
            allocated: h.allocated,
            logs: h.logs,
            console: h.console,
            log_bytes: h.log_bytes,
            records: h.records,
            promises,
            generators: h.generators.unwrap_or_default(),
            generator_pull_tails,
            running_generators: 0,
            regex: h.regex.unwrap_or_default(),
            date_updates: h.date_updates.unwrap_or_default(),
            rng: h.rng,
            urls: h.urls.unwrap_or_default(),
            search_params: h.search_params.unwrap_or_default(),
            headers: h.headers.unwrap_or_default(),
            collections: h.collections.unwrap_or_default(),
            collection_iterators: h.collection_iterators.unwrap_or_default(),
            pending_host_calls,
            jobs,
            tasks: Vec::new(),
            aborts: Vec::new(),
            truncated: h.truncated,
        }, host_workers)
    }
}

pub(super) fn is_marker(stmt: &Stmt) -> bool {
    matches!(&stmt.kind, S::Expr(expr) if is_suspend(expr))
}

pub(super) fn is_suspend(expr: &Expr) -> bool {
    matches!(&expr.kind, E::Call(callee, args)
        if args.is_empty() && matches!(&callee.kind, E::Name(name) if name == "suspend"))
}

pub(super) fn ready_to_pause(engine: &Engine) -> bool {
    let state = engine.state.lock().unwrap();
    all_running_calls_checkpointable(&state) && state.running_generators == 0 && state.promises.iter().enumerate().all(|(id, promise)| {
        state.pending_host_calls.contains_key(&id) || state.jobs.contains_key(&id)
            || promise.clone().now_or_never().is_some()
    })
}

fn all_running_calls_checkpointable(state: &State) -> bool {
    // Each pending entry owns a distinct running record. Don't infer that a
    // started call completed just because its promise sender was dropped.
    state.records.iter().filter(|record| record.status == "running").count()
        == state.pending_host_calls.len()
}

pub(super) fn non_checkpointable_calls(state: &State) -> impl Iterator<Item = &CallRecord> {
    let resumable: std::collections::BTreeSet<_> =
        state.pending_host_calls.values().map(PendingHostCall::record).collect();
    state.records.iter().enumerate().filter_map(move |(index, record)| {
        (record.status == "running" && !resumable.contains(&index)).then_some(record)
    })
}

fn blocked_checkpoint(state: &State, at: usize) -> Fault {
    let mut message = String::from("Cannot suspend with pending work; await all work before suspend()");
    for (index, record) in non_checkpointable_calls(state).take(5).enumerate() {
        if index == 4 {
            message.push_str(", and more");
            break;
        }
        message.push_str(if index == 0 { ". Pending tool calls: " } else { ", " });
        message.push_str(&record.id);
        message.push_str(" (");
        message.extend(record.path.chars().take(80));
        message.push(')');
    }
    fault("checkpoint", message, at, true)
}

pub(super) fn capture(
    engine: &Engine, frames: &[continuation::Frame], at: usize, depth: usize, requested: bool,
) -> R<Option<Vec<u8>>> {
    engine.step(at, depth)?;
    let mut parked = engine.parked.as_ref().expect("capture requires a durable run").lock().unwrap();
    let state = engine.state.lock().unwrap();
    if let Some(error) = &state.fatal {
        return Err(error.clone());
    }
    if state.running_generators != 0 {
        return if requested { Ok(None) } else {
            Err(fault("checkpoint", "Cannot suspend during a generator next() turn", at, true))
        };
    }
    if !all_running_calls_checkpointable(&state) {
        return if requested { Ok(None) } else { Err(blocked_checkpoint(&state, at)) };
    }
    let mut promises = Vec::with_capacity(state.promises.len());
    for (id, promise) in state.promises.iter().enumerate() {
        let saved = if let Some(call) = state.pending_host_calls.get(&id) {
            match call {
                PendingHostCall::Queued { record } => SavedPromise::Queued { record: *record },
                PendingHostCall::Observe { record, handle } => SavedPromise::Pending { record: *record, handle: handle.clone() },
                PendingHostCall::Replay { record } => SavedPromise::Replay { record: *record },
            }
        } else if let Some(job) = state.jobs.get(&id) {
            SavedPromise::Native(job.work.clone())
        } else {
            match promise.clone().now_or_never() {
                Some(Ok(value)) => SavedPromise::Ok(value),
                Some(Err(error)) => SavedPromise::Err(error),
                // A worker can commit after the optimistic readiness check.
                // Leave a live pause armed; an explicit suspend still fails.
                None if requested => return Ok(None),
                None => return Err(blocked_checkpoint(&state, at)),
            }
        };
        promises.push(saved);
    }
    let mut limits = (*engine.limits).clone();
    limits.wall_clock = engine.deadline.map(|end| end.saturating_duration_since(Instant::now()));
    let format = if promises.iter().any(|promise| matches!(promise,
            SavedPromise::Native(scheduler::Work::GeneratorPull { request, .. }) if !request.is_default_next())) {
            GENERATOR_REQUEST_FORMAT
        } else if promises.iter().any(|promise| matches!(promise, SavedPromise::Native(scheduler::Work::ArrayFromAsync(_)))) {
            ARRAY_FROM_ASYNC_FORMAT
        } else if promises.iter().any(|promise| matches!(promise, SavedPromise::Native(scheduler::Work::GeneratorPull { .. }))) {
            GENERATOR_PULL_FORMAT
        } else if !state.collection_iterators.is_empty() {
            COLLECTION_ITERATOR_FORMAT
        } else if !state.collections.is_empty() {
            COLLECTION_FORMAT
        } else if !state.regex.is_empty() {
            REGEX_FORMAT
        } else if promises.iter().any(|promise| matches!(promise, SavedPromise::Queued { .. }
            | SavedPromise::Native(scheduler::Work::OpenResolver | scheduler::Work::OpenThenableResolver { .. } | scheduler::Work::Thenable { .. }))) {
            QUEUED_FORMAT
        } else if promises.iter().any(|promise| matches!(promise, SavedPromise::Native(scheduler::Work::Select { .. }))) {
            SELECTION_FORMAT
        } else if promises.iter().any(|promise| matches!(promise, SavedPromise::Native(scheduler::Work::Reaction { .. }))) {
            REACTION_FORMAT
        } else {
            REPLAY_FORMAT
        };
    let mut format = format.to_owned();
    if engine.raw_reasons { format.push_str(RAW_REASONS_SUFFIX); }
    if !state.console.empty() { format.push_str("+console"); }
    if !state.prototypes.is_empty() || !state.null_prototypes.is_empty() { format.push_str("+proto"); }
    if !state.symbol_records.is_empty() { format.push_str("+symbols"); }
    if !state.literal_order.is_empty() { format.push_str("+order"); }
    if !state.attributes.is_empty() { format.push_str("+attrs"); }
    if !state.integrity.is_empty() { format.push_str("+integrity"); }
    if !state.template_sites.is_empty() { format.push_str("+templates"); }
    if !state.holes.is_empty() { format.push_str("+sparse"); }
    if !state.script_errors.is_empty() { format.push_str("+errors"); }
    if !engine.class_defs.is_empty() { format.push_str("+classes"); }
    if !state.date_updates.is_empty() { format.push_str(DATE_UPDATE_SUFFIX); }
    if state.rng.is_some() { format.push_str(RNG_SUFFIX); }
    let saved = Snapshot {
        format: format.as_str(),
        run_id: engine.run_id,
        code: engine.source.as_ref(),
        program_revision: Some(PROGRAM_REVISION),
        catalog: engine.catalog.as_slice(),
        next: 0,
        frames: Some(frames.to_vec()),
        limits,
        heap: SnapshotData {
            rng: state.rng,
            arrays: &state.arrays,
            holes: state.holes.clone(),
            template_sites: state.template_sites.clone(),
            integrity: state.integrity.clone(),
            attributes: state.attributes.clone(),
            prototypes: state.prototypes.clone(),
            null_prototypes: state.null_prototypes.clone(),
            objects: &state.objects,
            getters: state.getters.clone(),
            iterator_methods: state.iterator_methods.clone(),
            symbol_records: state.symbol_records.clone(),
            literal_order: state.literal_order.clone(),
            async_iterator_methods: state.async_iterator_methods.clone(),
            instances: state.instances.clone(),
            caught_errors: &state.caught_errors,
            script_errors: state.script_errors.clone(),
            envs: &state.envs,
            logs: &state.logs,
            console: state.console.clone(),
            records: &state.records,
            promises,
            generators: (!state.generators.is_empty()).then_some(&state.generators),
            regex: (!state.regex.is_empty()).then_some(&state.regex),
            date_updates: (!state.date_updates.is_empty()).then_some(&state.date_updates),
            collections: (!state.collections.is_empty()).then_some(&state.collections),
            collection_iterators: (!state.collection_iterators.is_empty()).then_some(&state.collection_iterators),
            urls: (!state.urls.is_empty()).then_some(&state.urls),
            search_params: (!state.search_params.is_empty()).then_some(&state.search_params),
            headers: (!state.headers.is_empty()).then_some(&state.headers),
            function_ids: state.function_ids,
            byte_codecs: (!state.byte_codecs.is_empty()).then_some(&state.byte_codecs),
            steps: state.steps,
            yield_at: state.yield_at,
            allocated: state.allocated,
            log_bytes: state.log_bytes,
            truncated: state.truncated,
        },
    };
    let bytes = bounded_json(&saved, MAX_CHECKPOINT_BYTES).map_err(|_| {
        fault("checkpoint", "Checkpoint exceeds the retained snapshot limit", at, true)
    })?;
    drop(state);
    // Serde's decoder has its own recursion limit. Never publish an unreadable snapshot.
    decode(&bytes).map_err(|_| fault("checkpoint", "Checkpoint exceeds the snapshot format limits", at, true))?;
    if engine.deadline.is_some_and(|end| Instant::now() >= end) {
        return Err(fault("timeout", "Execution wall-clock limit exceeded", at, true));
    }
    if engine.local.load(Ordering::Relaxed) || engine.external.load(Ordering::Relaxed) {
        return Err(fault("cancelled", "Execution cancelled", at, true));
    }
    *parked = true;
    Ok(Some(bytes))
}

fn decode(bytes: &[u8]) -> Result<Snapshot, ()> {
    if bytes.len() > MAX_CHECKPOINT_BYTES {
        return Err(());
    }
    let ((((saved, getter_links), links), codec_links), highest_error) = script_error::track(|| byte_codec::track_saved_links(|| {
        web_url::track_saved_links(|| getters::track(|| serde_json::from_slice::<Snapshot>(bytes)))
    }));
    let saved = saved.map_err(|_| ())?;
    let heap = &saved.heap;
    for scope in &heap.envs {
        match (scope.vars.get("#boundArgs"), scope.vars.get("#boundName")) {
            (None, None) => (),
            (Some((V::Array(id), true)), Some((V::Str(name), true))) if *id < heap.arrays.len() && name.starts_with("bound ") => (),
            _ => return Err(()),
        }
    }
    if highest_error.is_some_and(|id| id >= heap.script_errors.len()) { return Err(()); }
    if !getter_links.valid(&heap.getters, &heap.objects) { return Err(()); }
    if heap.symbol_records.values().any(|id|!getter_links.private(*id) || heap.prototypes.values().any(|p|p==id)){return Err(());}
    if !codec_links.valid(heap.byte_codecs.as_ref(), heap.allocated, saved.limits.max_data_bytes) {
        return Err(());
    }
    if !links.valid_regex(heap.regex.as_ref()) || !links.valid(heap.urls.as_ref(), heap.search_params.as_ref(), heap.headers.as_ref(),
        heap.collection_iterators.as_ref().map_or(0, Vec::len), heap.allocated, saved.limits.max_data_bytes) {
        return Err(());
    }
    Ok(saved)
}

pub(crate) fn validate_checkpoint(
    bytes: &[u8],
    catalog: &[ToolDescriptor],
    limits: &Limits,
) -> Result<(), &'static str> {
    let saved = decode(bytes).map_err(|_| "Invalid SillyScript checkpoint")?;
    let mut policy = limits.clone();
    saved.retain_legacy_policy(&mut policy);
    let limits = &policy;
    let program = lower::parse(&saved.code, limits)
        .map_err(|_| "Checkpoint source cannot be loaded by this SillyScript runtime")?;
    program.preflight(limits).map_err(|_| "Checkpoint source failed preflight")?;
    if !saved.compatible(catalog, limits, &program.body, &program.getters, &program.methods, &program.classes) {
        return Err("Checkpoint does not match this runtime, catalog or limits");
    }
    Ok(())
}

pub(crate) async fn start(
    code: ProgramInput<'_>,
    input: Option<&Value>,
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
    pause: &PauseHandle,
) -> DurableOutcome {
    durable(code, input, None, &Value::Null, host, limits, cancel, pause).await
}

async fn durable(
    code: ProgramInput<'_>,
    input: Option<&Value>,
    saved: Option<Snapshot>,
    value: &Value,
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
    pause: &PauseHandle,
) -> DurableOutcome {
    let mut suspended = None;
    let result = execute_inner(code, input, host, limits, cancel, saved, Some((&mut suspended, value, pause))).await;
    match suspended {
        Some(bytes) if result.ok => DurableOutcome::Suspended(bytes),
        _ => DurableOutcome::Finished(result),
    }
}

pub(crate) async fn resume(
    program: Option<&CompiledProgram>,
    bytes: &[u8],
    value: &Value,
    host: Arc<dyn ToolHost>,
    limits: Limits,
    cancel: Arc<AtomicBool>,
    pause: &PauseHandle,
) -> DurableOutcome {
    match decode(bytes).and_then(|saved| bounded_json(value, MAX_RESUME_VALUE_BYTES).map(|_| saved)) {
        Ok(saved) if program.is_none_or(|p| p.source() == saved.code && saved.program_revision == Some(PROGRAM_REVISION)) => {
            let source;
            let code = match program {
                Some(p) => ProgramInput::Compiled(p),
                None => { source = saved.code.clone(); ProgramInput::Source(&source) }
            };
            durable(code, None, Some(saved), value, host, limits, cancel, pause).await
        }
        _ => DurableOutcome::Finished(ExecutionResult {
            ok: false, value: Value::Null, logs: vec![], tool_calls: vec![], truncated: false,
            warnings: vec![], error: Some(Diagnostic {
                kind: "checkpoint".into(), message: "Invalid or mismatched composition checkpoint, or resume value exceeds 64 KiB".into(),
                line: None, column: None,
            }),
        }),
    }
}

pub(super) mod number {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(value.to_bits())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
        u64::deserialize(deserializer).map(f64::from_bits)
    }
}