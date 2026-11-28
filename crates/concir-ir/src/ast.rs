use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};

use crate::fqn;

fn default_version() -> String {
    "3.5.0".to_string()
}

fn default_form() -> String {
    "function".to_string()
}

fn is_function_form(s: &str) -> bool {
    s == "function"
}

/// A complete ConcIR program: a set of [`Module`]s with a single entry FQN.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    pub program: String,
    #[serde(default = "default_version")]
    pub version: String,
    pub modules: Vec<Module>,
    /// Entry function as an FQN: `module::function`.
    pub entry: String,
}

/// Exported names. `provides` uses short names only.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NameSet {
    #[serde(default)]
    pub resources: Vec<String>,
    #[serde(default)]
    pub functions: Vec<String>,
    #[serde(default)]
    pub types: Vec<String>,
}

/// Imported names. Resources stay FQN strings. Functions may be an FQN
/// string (name-only, backward compatible) or a [`FunctionSig`] object.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequireSet {
    #[serde(default)]
    pub resources: Vec<String>,
    #[serde(default)]
    pub functions: Vec<RequiredFunction>,
    #[serde(default)]
    pub types: Vec<String>,
}

impl RequireSet {
    pub fn function_names(&self) -> Vec<&str> {
        self.functions.iter().map(RequiredFunction::name).collect()
    }

    pub fn function_sig(&self, fqn: &str) -> Option<&FunctionSig> {
        self.functions.iter().find_map(|r| match r {
            RequiredFunction::Sig(sig) if sig.name == fqn => Some(sig),
            _ => None,
        })
    }
}

/// One `requires.functions` entry: a bare FQN or an imported signature.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum RequiredFunction {
    Name(String),
    Sig(FunctionSig),
}

impl RequiredFunction {
    pub fn name(&self) -> &str {
        match self {
            RequiredFunction::Name(n) => n,
            RequiredFunction::Sig(sig) => &sig.name,
        }
    }

    pub fn sig(&self) -> Option<&FunctionSig> {
        match self {
            RequiredFunction::Sig(sig) => Some(sig),
            RequiredFunction::Name(_) => None,
        }
    }
}

impl<'de> Deserialize<'de> for RequiredFunction {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::String(s) => Ok(RequiredFunction::Name(s)),
            serde_json::Value::Object(_) => {
                let sig: FunctionSig = serde_json::from_value(value).map_err(de::Error::custom)?;
                Ok(RequiredFunction::Sig(sig))
            }
            _ => Err(de::Error::custom(
                "requires.functions entry must be an FQN string or a function signature object",
            )),
        }
    }
}

/// Imported concurrency interface. Copied from the defining function so a
/// module can be generated without reading the callee body.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FunctionSig {
    /// FQN of the imported function (`module::entity`).
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub may_block: Option<bool>,
    #[serde(default, skip_serializing_if = "LockEffects::is_empty")]
    pub locks: LockEffects,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<ParamDecl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returns: Option<ParamDecl>,
}

/// Lock protocol of a function: what it acquires, releases, and requires held.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LockEffects {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acquires: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub releases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires_held: Vec<String>,
}

impl LockEffects {
    pub fn is_empty(&self) -> bool {
        self.acquires.is_empty() && self.releases.is_empty() && self.requires_held.is_empty()
    }
}

/// One ConcIR module: resources, protection, functions, and a name-resolution contract.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Module {
    pub name: String,
    #[serde(default)]
    pub provides: NameSet,
    #[serde(default)]
    pub requires: RequireSet,
    /// Module-level named types. Referenced as a short name in-module or
    /// as an FQN listed in `requires.types`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<TypeDef>,
    #[serde(default)]
    pub resources: Vec<Resource>,
    #[serde(default)]
    pub protection: Vec<Protection>,
    #[serde(default)]
    pub functions: Vec<Function>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub req: Vec<String>,
}

/// A named type in a module: `{"name": "Record", "type": {"Struct": ...}}`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TypeDef {
    pub name: String,
    #[serde(rename = "type", alias = "ty")]
    pub ty: BaseType,
}

// ──────────────────── Resources ────────────────────

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    pub name: String,
    pub kind: String,
    #[serde(rename = "type")]
    pub res_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<BaseType>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub init: Option<serde_json::Value>,
    /// Channel only: number of in-flight payload slots of `base`. Required
    /// (E001). `0` is rendezvous; `n ≥ 1` is a bounded buffer. Recv copies one
    /// slot into `channel_recv.dst`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capacity: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub req: Vec<String>,
}

// ──────────────────── BaseType ────────────────────

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArrayDef {
    pub elem: BaseType,
    pub len: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ComplexBaseType {
    Enum(Vec<String>),
    Struct(BTreeMap<String, BaseType>),
    Array(Box<ArrayDef>),
    /// Bounded Int value domain `[lo, hi]`, serialized as `{"Int": [lo, hi]}`.
    /// Keeps counter loops decidable (updates leaving the domain disable the
    /// transition in the CVN).
    BoundedInt {
        lo: i64,
        hi: i64,
    },
    /// Opaque sequential domain-data type hole (`{"Hole": {"description": ..., "req": [...]}}`
    /// or `{"Hole": "description"}`). Lowered to a compilable placeholder struct in
    /// `src/domain.rs` and filled in Stage 3 without introducing concurrency primitives.
    Hole {
        description: Option<String>,
        req: Vec<String>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RawTypeHole {
    #[serde(default, alias = "desc", skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    req: Vec<String>,
}

impl Serialize for ComplexBaseType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            ComplexBaseType::Enum(variants) => map.serialize_entry("Enum", variants)?,
            ComplexBaseType::Struct(fields) => map.serialize_entry("Struct", fields)?,
            ComplexBaseType::Array(def) => map.serialize_entry("Array", def)?,
            ComplexBaseType::BoundedInt { lo, hi } => map.serialize_entry("Int", &(*lo, *hi))?,
            ComplexBaseType::Hole { description, req } => map.serialize_entry(
                "Hole",
                &RawTypeHole {
                    description: description.clone(),
                    req: req.clone(),
                },
            )?,
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for ComplexBaseType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        let object = value
            .as_object()
            .ok_or_else(|| de::Error::custom("complex base type must be a single-key object"))?;
        if object.len() != 1 {
            return Err(de::Error::custom(
                "complex base type must have exactly one key",
            ));
        }
        let (key, val) = object.iter().next().unwrap();
        match key.as_str() {
            "Enum" => serde_json::from_value(val.clone())
                .map(ComplexBaseType::Enum)
                .map_err(de::Error::custom),
            "Struct" => serde_json::from_value(val.clone())
                .map(ComplexBaseType::Struct)
                .map_err(de::Error::custom),
            "Array" => serde_json::from_value(val.clone())
                .map(ComplexBaseType::Array)
                .map_err(de::Error::custom),
            "Int" => {
                let bounds: Vec<i64> =
                    serde_json::from_value(val.clone()).map_err(de::Error::custom)?;
                if bounds.len() != 2 || bounds[0] > bounds[1] {
                    return Err(de::Error::custom(
                        "bounded Int must be [lo, hi] with lo <= hi",
                    ));
                }
                Ok(ComplexBaseType::BoundedInt {
                    lo: bounds[0],
                    hi: bounds[1],
                })
            }
            "Hole" => match val {
                serde_json::Value::String(s) => Ok(ComplexBaseType::Hole {
                    description: Some(s.clone()),
                    req: Vec::new(),
                }),
                serde_json::Value::Null => Ok(ComplexBaseType::Hole {
                    description: None,
                    req: Vec::new(),
                }),
                serde_json::Value::Object(_) => {
                    let raw: RawTypeHole =
                        serde_json::from_value(val.clone()).map_err(de::Error::custom)?;
                    Ok(ComplexBaseType::Hole {
                        description: raw.description,
                        req: raw.req,
                    })
                }
                _ => Err(de::Error::custom(
                    "Hole type must be an object {\"description\": ..., \"req\": [...]} or a string",
                )),
            },
            other => Err(de::Error::custom(format!(
                "unknown complex base type key: \"{other}\""
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum BaseType {
    Primitive(String),
    Complex(ComplexBaseType),
}

impl Serialize for BaseType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            BaseType::Primitive(s) => serializer.serialize_str(s),
            BaseType::Complex(c) => c.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for BaseType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        match value {
            serde_json::Value::String(s) => Ok(BaseType::Primitive(s)),
            serde_json::Value::Object(_) => {
                let complex: ComplexBaseType =
                    serde_json::from_value(value).map_err(de::Error::custom)?;
                Ok(BaseType::Complex(complex))
            }
            _ => Err(de::Error::custom("base type must be a string or object")),
        }
    }
}

impl fmt::Display for BaseType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BaseType::Primitive(s) => write!(f, "{s}"),
            BaseType::Complex(ComplexBaseType::Enum(variants)) => {
                write!(f, "Enum{{{}}}", variants.join(", "))
            }
            BaseType::Complex(ComplexBaseType::Struct(fields)) => {
                let parts: Vec<String> = fields.iter().map(|(k, v)| format!("{k}: {v}")).collect();
                write!(f, "Struct{{{}}}", parts.join(", "))
            }
            BaseType::Complex(ComplexBaseType::Array(def)) => {
                write!(f, "Array<{}, {}>", def.elem, def.len)
            }
            BaseType::Complex(ComplexBaseType::BoundedInt { lo, hi }) => {
                write!(f, "Int{{{lo}..={hi}}}")
            }
            BaseType::Complex(ComplexBaseType::Hole { description, .. }) => match description {
                Some(d) => write!(f, "Hole({d})"),
                None => write!(f, "Hole"),
            },
        }
    }
}

// ──────────────────── Protection ────────────────────

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Protection {
    pub var: String,
    pub lock: String,
}

// ──────────────────── Function ────────────────────

/// A typed data-flow declaration: a function parameter or return value.
/// `modeled` controls whether the value is materialized in the CVN variable
/// store (see `doc/syntax/function.md`). Unmodeled values are codegen-only placeholders
/// and never enter the net.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ParamDecl {
    pub name: String,
    #[serde(rename = "type")]
    pub param_type: BaseType,
    #[serde(default)]
    pub modeled: bool,
}

/// A function-local slot. Same projection flag as [`ParamDecl`], plus optional init.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LocalDecl {
    pub name: String,
    #[serde(rename = "type")]
    pub local_type: BaseType,
    #[serde(default)]
    pub modeled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Function {
    pub name: String,
    /// Body / execution: `"normal"` or `"async"`.
    pub kind: String,
    /// Callable form: `"function"` (default) or `"closure"`. Codegen hint
    /// only; `spawn` may target either.
    #[serde(default = "default_form", skip_serializing_if = "is_function_form")]
    pub form: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<ParamDecl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returns: Option<ParamDecl>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locals: Vec<LocalDecl>,
    /// Statement list. Empty body is a nobody function (codegen placeholder).
    /// Sequential fallthrough: a non-control statement continues at the next
    /// entry. `goto` / `branch` / `switch` / `return` / `select` transfer control.
    #[serde(default)]
    pub body: Vec<Stmt>,
    /// Structured Surface IR (`SCIR` v4.0) function body. Lowered deterministically
    /// into `body` by [`Program::ensure_lowered`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub structured_body: Vec<crate::scir::StructuredStmt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effects: Option<FunctionEffects>,
    /// Declared blocking: `true` / `false`. Omitted = infer from the body
    /// (nobody functions stay unspecified).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub may_block: Option<bool>,
    /// Lock protocol. On a nobody function this *is* the interface.
    #[serde(default, skip_serializing_if = "LockEffects::is_empty")]
    pub locks: LockEffects,
    /// Max concurrent activations when this function is a spawn / scope /
    /// `async_call` target. Tokens still share one body (no instance id).
    /// `None` = unbounded over-approx.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub req: Vec<String>,
}

impl Function {
    pub fn is_async(&self) -> bool {
        self.kind == "async"
    }

    pub fn is_closure(&self) -> bool {
        self.form == "closure"
    }

    /// Body contains a blocking op, or is empty while `may_block` is declared true.
    pub fn body_may_block(&self) -> bool {
        self.body.iter().any(|s| s.op.is_blocking())
    }

    /// Effective blocking flag: explicit `may_block`, else inferred from the body.
    /// Nobody functions with no declaration stay `None`.
    pub fn effective_may_block(&self) -> Option<bool> {
        if self.may_block.is_some() {
            return self.may_block;
        }
        if self.body.is_empty() {
            return None;
        }
        Some(self.body_may_block())
    }

    pub fn to_sig(&self, fqn: impl Into<String>) -> FunctionSig {
        FunctionSig {
            name: fqn.into(),
            kind: Some(self.kind.clone()),
            may_block: self.effective_may_block(),
            locks: self.locks.clone(),
            params: self.params.clone(),
            returns: self.returns.clone(),
        }
    }

    /// CFG successors of `body[i]`. Non-control ops fall through to `body[i+1]`.
    pub fn successors(&self, i: usize) -> Vec<&str> {
        let next = self.body.get(i + 1);
        self.body[i].successors(next)
    }
}

/// Data-footprint hint for a body-less function.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionEffects {
    #[serde(default)]
    pub reads: Vec<String>,
    #[serde(default)]
    pub writes: Vec<String>,
}

// ──────────────────── Statement (CFG node) ────────────────────

/// One modeled data update inside a [`Op::SeqHole`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ModeledUpdate {
    pub target: String,
    pub expr: String,
}

/// Explicit atomic memory ordering (`std::sync::atomic::Ordering`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub enum MemoryOrdering {
    #[serde(alias = "relaxed", alias = "RELAXED")]
    Relaxed,
    #[serde(alias = "acquire", alias = "ACQUIRE")]
    Acquire,
    #[serde(alias = "release", alias = "RELEASE")]
    Release,
    #[serde(alias = "acq_rel", alias = "ACQ_REL", alias = "acqrel")]
    AcqRel,
    #[serde(alias = "seq_cst", alias = "SEQ_CST", alias = "seqcst")]
    SeqCst,
}

impl MemoryOrdering {
    pub fn rust_expr(self) -> &'static str {
        match self {
            MemoryOrdering::Relaxed => "std::sync::atomic::Ordering::Relaxed",
            MemoryOrdering::Acquire => "std::sync::atomic::Ordering::Acquire",
            MemoryOrdering::Release => "std::sync::atomic::Ordering::Release",
            MemoryOrdering::AcqRel => "std::sync::atomic::Ordering::AcqRel",
            MemoryOrdering::SeqCst => "std::sync::atomic::Ordering::SeqCst",
        }
    }

    pub fn is_acquire_or_stronger(self) -> bool {
        matches!(self, Self::Acquire | Self::AcqRel | Self::SeqCst)
    }

    pub fn is_release_or_stronger(self) -> bool {
        matches!(self, Self::Release | Self::AcqRel | Self::SeqCst)
    }
}

/// One CFG node: a `sid` plus a tagged [`Op`].
///
/// JSON is flat: `{ "sid": "s1", "kind": "mutex_lock", "resource": "mtx" }`.
/// Non-control ops fall through to the next statement in `Function.body`.
/// Control ops (`goto`, `branch`, `switch`, `return`, `select`) name successors.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Stmt {
    pub sid: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub req: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<String>,
    #[serde(flatten)]
    pub op: Op,
}

/// Tagged operation. Control-flow kinds live here; there is no separate terminator.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum Op {
    #[serde(rename = "nop")]
    Nop,
    #[serde(rename = "assign_local")]
    AssignLocal { target: String, expr: String },
    #[serde(rename = "read_shared")]
    ReadShared {
        resource: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dst: Option<String>,
    },
    #[serde(rename = "write_shared")]
    WriteShared { resource: String, expr: String },
    #[serde(rename = "abstract_step")]
    AbstractStep {
        #[serde(default)]
        reads: Vec<String>,
        #[serde(default)]
        writes: Vec<String>,
        #[serde(default)]
        desc: String,
    },
    /// Sequential fill site. Executes atomically as a silent (`tau`) step
    /// applying `updates_modeled` simultaneously. `id` is unique per function.
    #[serde(rename = "seq_hole")]
    SeqHole {
        id: String,
        #[serde(default)]
        desc: String,
        #[serde(default)]
        reads: Vec<String>,
        #[serde(default)]
        writes: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        updates_modeled: Vec<ModeledUpdate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_type: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        req: Vec<String>,
    },
    #[serde(rename = "atomic_load")]
    AtomicLoad {
        resource: String,
        dst: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ordering: Option<MemoryOrdering>,
    },
    #[serde(rename = "atomic_store")]
    AtomicStore {
        resource: String,
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ordering: Option<MemoryOrdering>,
    },
    #[serde(rename = "atomic_cas")]
    AtomicCas {
        resource: String,
        expected: String,
        desired: String,
        /// Pre-CAS snapshot of `resource` (old value), same type as the Atomic
        /// `base`. Not a Bool success flag. Success is `dst == expected`.
        dst: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ordering: Option<MemoryOrdering>,
    },
    #[serde(rename = "mutex_lock")]
    MutexLock { resource: String },
    #[serde(rename = "mutex_unlock")]
    MutexUnlock { resource: String },
    #[serde(rename = "rwlock_read")]
    RwLockRead { resource: String },
    #[serde(rename = "rwlock_write")]
    RwLockWrite { resource: String },
    #[serde(rename = "rwlock_unlock")]
    RwLockUnlock { resource: String },
    #[serde(rename = "channel_send")]
    ChannelSend { channel: String, value: String },
    #[serde(rename = "channel_recv")]
    ChannelRecv {
        channel: String,
        /// Popped payload (Channel `base`). `"_"` discards. The buffer itself
        /// is the Channel resource's `capacity` slots.
        dst: String,
    },
    #[serde(rename = "condvar_wait")]
    CondvarWait { condvar: String, lock: String },
    #[serde(rename = "condvar_notify")]
    CondvarNotify { condvar: String },
    #[serde(rename = "condvar_notify_all")]
    CondvarNotifyAll { condvar: String },
    #[serde(rename = "semaphore_acquire")]
    SemaphoreAcquire {
        resource: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<i64>,
    },
    #[serde(rename = "semaphore_release")]
    SemaphoreRelease {
        resource: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<i64>,
    },
    #[serde(rename = "call")]
    Func {
        func: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dst: Option<String>,
    },
    #[serde(rename = "spawn")]
    Spawn {
        func: String,
        #[serde(default)]
        args: Vec<String>,
        handle: String,
    },
    /// Spawn each function in `funcs` in a `thread::scope` and join them all
    /// before falling through (`handlers.join_all`). Repeat with `branch`, not
    /// by listing the same name N times as a count.
    #[serde(rename = "scope")]
    Scope { funcs: Vec<String> },
    #[serde(rename = "join")]
    Join { handle: String },
    #[serde(rename = "async_call")]
    AsyncCall {
        func: String,
        #[serde(default)]
        args: Vec<String>,
        handle: String,
    },
    #[serde(rename = "await")]
    Await { handle: String },
    #[serde(rename = "goto")]
    Goto { target: String },
    #[serde(rename = "branch")]
    Branch {
        cond: String,
        then: String,
        #[serde(rename = "else")]
        else_target: String,
    },
    #[serde(rename = "switch")]
    Switch {
        var: String,
        cases: BTreeMap<String, String>,
        default: String,
    },
    #[serde(rename = "return")]
    Return {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<String>,
    },
    #[serde(rename = "select")]
    Select {
        branches: Vec<SelectBranch>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        default: Option<String>,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SelectBranch {
    pub guard: SelectGuard,
    pub target: String,
}

/// Blocking operations allowed as `select` guards.
///
/// Each variant uses the **same tagged JSON object** as the corresponding
/// [`Op`] (`kind` plus the same fields). `channel_recv` therefore carries
/// `dst`: the payload popped from the Channel's `capacity` slots.
///
/// `condvar_wait` is not a `select!` candidate in sync Rust (`Condvar::wait`
/// is a blocking primitive). It is only legal in an `async` function on an
/// `Async`-mode Condvar; the translator maps it to `Notify` / `watch` or a
/// timeout race. See `doc/syntax/statement.md`.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum SelectGuard {
    #[serde(rename = "channel_recv")]
    ChannelRecv {
        channel: String,
        /// Same as [`Op::ChannelRecv`]: popped payload, or `"_"` to discard.
        dst: String,
    },
    #[serde(rename = "condvar_wait")]
    CondvarWait { condvar: String, lock: String },
    #[serde(rename = "semaphore_acquire")]
    SemaphoreAcquire { resource: String },
}

// ──────────────────── Helpers ────────────────────

impl Program {
    /// True if any function carries an unlowered `structured_body`.
    pub fn has_structured_bodies(&self) -> bool {
        self.modules
            .iter()
            .any(|m| m.functions.iter().any(|f| !f.structured_body.is_empty()))
    }

    /// Deterministically lower all `structured_body` functions into flat `body`
    /// statements and return the [`crate::scir::TraceMap`].
    pub fn ensure_lowered(&mut self) -> Result<crate::scir::TraceMap, String> {
        crate::scir::lower_program(self)
    }

    pub fn lookup_module(&self, name: &str) -> Option<&Module> {
        self.modules.iter().find(|m| m.name == name)
    }

    /// Visit every statement: `(module_idx, fn_idx, stmt_idx, module, function, stmt)`.
    pub fn walk_stmts<F>(&self, mut visit: F)
    where
        F: FnMut(usize, usize, usize, &Module, &Function, &Stmt),
    {
        for (mi, m) in self.modules.iter().enumerate() {
            for (fi, f) in m.functions.iter().enumerate() {
                for (si, s) in f.body.iter().enumerate() {
                    visit(mi, fi, si, m, f, s);
                }
            }
        }
    }

    pub fn fn_path(mi: usize, fi: usize) -> String {
        format!("modules[{mi}].functions[{fi}]")
    }

    pub fn stmt_path(mi: usize, fi: usize, si: usize) -> String {
        format!("modules[{mi}].functions[{fi}].body[{si}]")
    }

    /// Control location `module::function.sid`.
    pub fn stmt_location(module: &Module, function: &Function, stmt: &Stmt) -> String {
        fqn::location(&module.name, &function.name, &stmt.sid)
    }

    /// Function-level location `module::function` (no sid).
    pub fn fn_location(module: &Module, function: &Function) -> String {
        fqn::fqn(&module.name, &function.name)
    }

    /// Resolve a function name from `from_module` (short or FQN).
    pub fn lookup_function(&self, from_module: &str, name: &str) -> Option<(&Module, &Function)> {
        let (module, entity) = if let Some(pair) = fqn::split_fqn(name) {
            pair
        } else {
            (from_module, name)
        };
        let m = self.lookup_module(module)?;
        let f = m.functions.iter().find(|f| f.name == entity)?;
        Some((m, f))
    }

    pub fn lookup_type(&self, from_module: &str, name: &str) -> Option<(&Module, &TypeDef)> {
        let (module, entity) = if let Some(pair) = fqn::split_fqn(name) {
            pair
        } else {
            (from_module, name)
        };
        let m = self.lookup_module(module)?;
        let t = m.types.iter().find(|t| t.name == entity)?;
        Some((m, t))
    }

    pub fn lookup_resource(&self, from_module: &str, name: &str) -> Option<(&Module, &Resource)> {
        let (module, entity) = if let Some(pair) = fqn::split_fqn(name) {
            pair
        } else {
            (from_module, name)
        };
        let m = self.lookup_module(module)?;
        let r = m.resources.iter().find(|r| r.name == entity)?;
        Some((m, r))
    }
}

impl Stmt {
    /// Combined requirement tags from this statement and (if `SeqHole`) its op.
    pub fn effective_req(&self) -> Vec<String> {
        let mut out = self.req.clone();
        if let Op::SeqHole { req, .. } = &self.op {
            for r in req {
                if !out.contains(r) {
                    out.push(r.clone());
                }
            }
        }
        out
    }

    pub fn is_return(&self) -> bool {
        matches!(self.op, Op::Return { .. })
    }

    pub fn is_control(&self) -> bool {
        matches!(
            self.op,
            Op::Goto { .. }
                | Op::Branch { .. }
                | Op::Switch { .. }
                | Op::Return { .. }
                | Op::Select { .. }
        )
    }

    /// Named successors, or the next statement's sid on fallthrough.
    pub fn successors<'a>(&'a self, next: Option<&'a Stmt>) -> Vec<&'a str> {
        match &self.op {
            Op::Goto { target } => vec![target.as_str()],
            Op::Branch {
                then, else_target, ..
            } => vec![then.as_str(), else_target.as_str()],
            Op::Switch { cases, default, .. } => {
                let mut v: Vec<&str> = cases.values().map(String::as_str).collect();
                v.push(default);
                v
            }
            Op::Return { .. } => vec![],
            Op::Select { branches, default } => {
                let mut v: Vec<&str> = branches.iter().map(|b| b.target.as_str()).collect();
                if let Some(d) = default {
                    v.push(d);
                }
                v
            }
            _ => match next {
                Some(n) => vec![n.sid.as_str()],
                _ => vec![],
            },
        }
    }

    pub fn branch_cond(&self) -> Option<&str> {
        match &self.op {
            Op::Branch { cond, .. } => Some(cond),
            _ => None,
        }
    }

    pub fn switch(&self) -> Option<(&str, &BTreeMap<String, String>, &str)> {
        match &self.op {
            Op::Switch {
                var,
                cases,
                default,
            } => Some((var, cases, default)),
            _ => None,
        }
    }
}

impl Op {
    pub fn shared_var_access(&self) -> Option<(&str, bool)> {
        match self {
            Op::ReadShared { resource, .. } => Some((resource, false)),
            Op::WriteShared { resource, .. } => Some((resource, true)),
            _ => None,
        }
    }

    /// Expression strings in r-value position (still stored as JSON strings).
    pub fn rvalue_exprs(&self) -> Vec<&str> {
        match self {
            Op::AssignLocal { expr, .. } | Op::WriteShared { expr, .. } => vec![expr],
            Op::AtomicStore { value, .. } | Op::ChannelSend { value, .. } => vec![value],
            Op::AtomicCas {
                expected, desired, ..
            } => vec![expected, desired],
            Op::Func { args, .. } | Op::Spawn { args, .. } | Op::AsyncCall { args, .. } => {
                args.iter().map(String::as_str).collect()
            }
            Op::Return { value: Some(value) } => vec![value],
            Op::Branch { cond, .. } => vec![cond],
            Op::SeqHole {
                updates_modeled, ..
            } => updates_modeled.iter().map(|u| u.expr.as_str()).collect(),
            _ => vec![],
        }
    }

    pub fn callee_funcs(&self) -> Vec<&str> {
        match self {
            Op::Func { func, .. } | Op::Spawn { func, .. } | Op::AsyncCall { func, .. } => {
                vec![func.as_str()]
            }
            Op::Scope { funcs } => funcs.iter().map(String::as_str).collect(),
            _ => vec![],
        }
    }

    pub fn resource_name(&self) -> Option<&str> {
        match self {
            Op::MutexLock { resource, .. }
            | Op::MutexUnlock { resource, .. }
            | Op::RwLockRead { resource, .. }
            | Op::RwLockWrite { resource, .. }
            | Op::RwLockUnlock { resource, .. }
            | Op::SemaphoreAcquire { resource, .. }
            | Op::SemaphoreRelease { resource, .. }
            | Op::AtomicLoad { resource, .. }
            | Op::AtomicStore { resource, .. }
            | Op::AtomicCas { resource, .. } => Some(resource),
            Op::ChannelSend { channel, .. } | Op::ChannelRecv { channel, .. } => Some(channel),
            Op::CondvarWait { condvar, .. }
            | Op::CondvarNotify { condvar, .. }
            | Op::CondvarNotifyAll { condvar, .. } => Some(condvar),
            Op::ReadShared { resource, .. } | Op::WriteShared { resource, .. } => Some(resource),
            _ => None,
        }
    }

    /// Resource names in a sequential footprint (`abstract_step` / `seq_hole`).
    pub fn footprint(&self) -> Option<(&[String], &[String])> {
        match self {
            Op::AbstractStep { reads, writes, .. } | Op::SeqHole { reads, writes, .. } => {
                Some((reads, writes))
            }
            _ => None,
        }
    }

    pub fn is_lock_acquire(&self) -> Option<&str> {
        match self {
            Op::MutexLock { resource }
            | Op::RwLockRead { resource }
            | Op::RwLockWrite { resource } => Some(resource),
            _ => None,
        }
    }

    pub fn is_lock_release(&self) -> Option<&str> {
        match self {
            Op::MutexUnlock { resource } | Op::RwLockUnlock { resource } => Some(resource),
            _ => None,
        }
    }

    pub fn is_await_like(&self) -> bool {
        matches!(self, Op::Await { .. })
    }

    pub fn is_blocking(&self) -> bool {
        matches!(
            self,
            Op::Await { .. }
                | Op::Join { .. }
                | Op::Scope { .. }
                | Op::ChannelSend { .. }
                | Op::ChannelRecv { .. }
                | Op::MutexLock { .. }
                | Op::RwLockRead { .. }
                | Op::RwLockWrite { .. }
                | Op::SemaphoreAcquire { .. }
                | Op::CondvarWait { .. }
                | Op::Select { .. }
        )
    }
}

impl SelectGuard {
    pub fn resource_name(&self) -> Option<&str> {
        match self {
            SelectGuard::ChannelRecv { channel, .. } => Some(channel),
            SelectGuard::CondvarWait { condvar, .. } => Some(condvar),
            SelectGuard::SemaphoreAcquire { resource } => Some(resource),
        }
    }
}
