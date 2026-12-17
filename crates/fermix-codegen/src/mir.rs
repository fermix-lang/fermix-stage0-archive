//! Minimal low-level MIR (Mid-level Intermediate Representation) for Fermix M1 codegen.

use fermix_abi::{AbiType, AbiVersion, PrimitiveType, StructDef};

/// Type representation in Fermix low-level MIR.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MirType {
    Unit,
    Bool,
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    Isize,
    Usize,
    F32,
    F64,
    /// Opaque raw pointer (`void*`).
    Ptr,
    /// Null-terminated immutable C string (`const char *`).
    Str,
    /// `(ptr, len)` fat slice.
    Slice(Box<MirType>),
    /// Register-friendly tagged `Result<ok, err>`.
    Result {
        ok: Box<MirType>,
        err: Box<MirType>,
    },
    /// Fixed-size stack array `[elem; len]`.
    Array {
        elem: Box<MirType>,
        len: usize,
    },
    /// By-value `frozen struct` defined in the current module.
    FrozenStruct(String),
    /// Opaque pointer handle (`void*`) to a `resilient struct` managed via `ValueWitnessTable`.
    ResilientHandle(String),
    /// Tagged union `enum` defined in the current module.
    Enum(String),
    /// Dynamic witness fat pointer `{ void *data; const Vtable *vtable; }` for an interface.
    DynInterface(String),
    /// Typed mutable pointer (`T *`), e.g. returned by `-> inout T` subscript projections.
    MutPtr(Box<MirType>),
}

impl MirType {
    /// Converts a `MirType` into its canonical ABI fingerprint string for symbol mangling.
    pub fn abi_fingerprint(&self) -> String {
        match self {
            Self::Unit => "unit".to_string(),
            Self::Bool => "bool".to_string(),
            Self::I8 => "i8".to_string(),
            Self::U8 => "u8".to_string(),
            Self::I16 => "i16".to_string(),
            Self::U16 => "u16".to_string(),
            Self::I32 => "i32".to_string(),
            Self::U32 => "u32".to_string(),
            Self::I64 => "i64".to_string(),
            Self::U64 => "u64".to_string(),
            Self::Isize => "isize".to_string(),
            Self::Usize => "usize".to_string(),
            Self::F32 => "f32".to_string(),
            Self::F64 => "f64".to_string(),
            Self::Ptr => "ptr".to_string(),
            Self::Str => "str".to_string(),
            Self::Slice(elem) => format!("slice<{}>", elem.abi_fingerprint()),
            Self::Result { ok, err } => {
                format!("result<{},{}>", ok.abi_fingerprint(), err.abi_fingerprint())
            }
            Self::Array { elem, len } => format!("array<{};{len}>", elem.abi_fingerprint()),
            Self::FrozenStruct(name) => format!("frozen<{name}>"),
            Self::ResilientHandle(name) => format!("resilient_ptr<{name}>"),
            Self::Enum(name) => format!("enum<{name}>"),
            Self::DynInterface(name) => format!("dyn<{name}>"),
            Self::MutPtr(inner) => format!("mut_ptr<{}>", inner.abi_fingerprint()),
        }
    }

    /// Convenience constructor for a register-friendly `Result<ok, err>` type.
    pub fn result(ok: MirType, err: MirType) -> Self {
        Self::Result {
            ok: Box::new(ok),
            err: Box::new(err),
        }
    }

    /// Converts a primitive `MirType` to `AbiType` (used for ABI layout computation).
    pub fn to_abi_type(&self) -> Option<AbiType> {
        match self {
            Self::Unit => Some(AbiType::Primitive(PrimitiveType::Unit)),
            Self::Bool => Some(AbiType::Primitive(PrimitiveType::Bool)),
            Self::I8 => Some(AbiType::Primitive(PrimitiveType::I8)),
            Self::U8 => Some(AbiType::Primitive(PrimitiveType::U8)),
            Self::I16 => Some(AbiType::Primitive(PrimitiveType::I16)),
            Self::U16 => Some(AbiType::Primitive(PrimitiveType::U16)),
            Self::I32 => Some(AbiType::Primitive(PrimitiveType::I32)),
            Self::U32 => Some(AbiType::Primitive(PrimitiveType::U32)),
            Self::I64 => Some(AbiType::Primitive(PrimitiveType::I64)),
            Self::U64 => Some(AbiType::Primitive(PrimitiveType::U64)),
            Self::Isize => Some(AbiType::Primitive(PrimitiveType::Isize)),
            Self::Usize => Some(AbiType::Primitive(PrimitiveType::Usize)),
            Self::F32 => Some(AbiType::Primitive(PrimitiveType::F32)),
            Self::F64 => Some(AbiType::Primitive(PrimitiveType::F64)),
            Self::Ptr | Self::Str | Self::ResilientHandle(_) | Self::MutPtr(_) => {
                Some(AbiType::Ptr)
            }
            Self::Slice(elem) => Some(AbiType::Slice(Box::new(elem.to_abi_type()?))),
            Self::Result { ok, err } => Some(AbiType::Result {
                ok: Box::new(ok.to_abi_type()?),
                err: Box::new(err.to_abi_type()?),
            }),
            Self::Array { elem, len } => Some(AbiType::Array {
                elem: Box::new(elem.to_abi_type()?),
                len: *len,
            }),
            Self::FrozenStruct(_) | Self::Enum(_) | Self::DynInterface(_) => None,
        }
    }
}

/// Scalar constant literals in MIR.
#[derive(Debug, Clone, PartialEq)]
pub enum ConstValue {
    Bool(bool),
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    Usize(usize),
    F32(f32),
    F64(f64),
    Str(String),
}

/// Operand in MIR expressions.
#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    Local(String),
    Const(ConstValue),
}

/// Binary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

/// Unary operators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
}

/// Target of a function call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallTarget {
    /// Function defined in the current `MirModule`.
    Local(String),
    /// External Fermix-mangled function imported from another module / `.so`.
    Extern { module: String, name: String },
    /// Unmangled foreign C ABI function (`extern "C"`).
    ExternC(String),
}

/// Right-hand-side expression evaluated into a local variable.
#[derive(Debug, Clone, PartialEq)]
pub enum Rvalue {
    Use(Operand),
    Binary {
        op: BinOp,
        lhs: Operand,
        rhs: Operand,
    },
    Unary {
        op: UnaryOp,
        operand: Operand,
    },
    /// Explicit scalar / pointer cast `(target_ty)(val)`.
    Cast {
        val: Operand,
        target_ty: MirType,
    },
    /// Creates a `(ptr, len)` slice referencing an array local.
    MakeSlice {
        array_local: String,
        elem_ty: MirType,
        len: Operand,
    },
    /// Reads `.len` from a `(ptr, len)` slice.
    SliceLen(Operand),
    /// Bounds-checked element load from a `(ptr, len)` slice (traps on out-of-bounds).
    SliceIndex {
        slice: Operand,
        index: Operand,
    },
    /// Reads an element from a fixed-size array local or parameter.
    ArrayGet {
        array: Operand,
        index: Operand,
    },
    /// Constructs a register-friendly `Result::Ok(value)`.
    MakeResultOk {
        ok_ty: MirType,
        err_ty: MirType,
        value: Operand,
    },
    /// Constructs a register-friendly `Result::Err(value)`.
    MakeResultErr {
        ok_ty: MirType,
        err_ty: MirType,
        value: Operand,
    },
    /// Alias constructor for register-friendly `Result::Ok(value)` (`ok`).
    ResultOk {
        ok_ty: MirType,
        err_ty: MirType,
        value: Operand,
    },
    /// Alias constructor for register-friendly `Result::Err(value)` (`fail`).
    ResultErr {
        ok_ty: MirType,
        err_ty: MirType,
        value: Operand,
    },
    /// Returns `true` if `Result.tag == 0`.
    ResultIsOk(Operand),
    /// Unwraps `Result::Ok` (traps if `tag != 0`).
    ResultUnwrapOk(Operand),
    /// Unwraps `Result::Err` (traps if `tag != 1`).
    ResultUnwrapErr(Operand),
    /// Initializes a `frozen struct` by value.
    FrozenStructInit {
        struct_name: String,
        fields: Vec<(String, Operand)>,
    },
    /// Reads a field from a `frozen struct` value.
    FrozenFieldGet {
        target: Operand,
        field: String,
    },
    /// Reads a field from a `frozen struct` through an erased `void *` pointer (e.g. witness `self`).
    PtrDerefFrozenField {
        ptr: Operand,
        struct_name: String,
        field: String,
    },
    /// Reads an indexed element from an array field of a `frozen struct` (SoA access).
    FrozenFieldIndexGet {
        target: Operand,
        field: String,
        index: Operand,
    },
    /// Allocates and default-initializes a `resilient struct` via its `ValueWitnessTable`.
    ResilientAllocDefault {
        struct_name: String,
    },
    /// Clones a `resilient struct` via its `ValueWitnessTable` (`size`/`align` + `init_with_copy`).
    ResilientClone {
        struct_name: String,
        src: Operand,
    },
    /// Queries runtime `vwt->size` for a `resilient struct`.
    ResilientRuntimeSize {
        struct_name: String,
    },
    /// Queries runtime `vwt->align` for a `resilient struct`.
    ResilientRuntimeAlign {
        struct_name: String,
    },
    /// Reads a concrete field of a `resilient struct` inside its defining library.
    ResilientLocalFieldGet {
        self_ptr: Operand,
        struct_name: String,
        field: String,
    },
    /// Reads a public field of an imported `resilient struct` via its exported ABI getter.
    ResilientExternFieldGet {
        handle: Operand,
        struct_name: String,
        field: String,
    },
    /// Constructs a tagged `enum` variant with optional payload fields.
    EnumConstruct {
        enum_name: String,
        variant: String,
        tag: u32,
        payload: Vec<(String, Operand)>,
    },
    /// Extracts a payload field from a tagged `enum` variant.
    EnumPayload {
        scrutinee: Operand,
        variant: String,
        field: String,
    },
    /// Packs a local value and its static witness table into a `dyn Interface` fat pointer.
    MakeDynObject {
        interface_name: String,
        concrete_type: String,
        data_local: String,
    },
    /// Invokes a method dynamically through a `dyn Interface` witness table returning a value.
    DynCall {
        receiver: Operand,
        interface_name: String,
        method: String,
        args: Vec<Operand>,
    },
    /// Takes the mutable address (`&root.f1.f2`) of a local or `inout` parameter place.
    AddrOfPlace {
        root: String,
        fields: Vec<String>,
    },
    /// Takes the mutable address (`&root.f1[index]`) of an indexed element in a place.
    AddrOfIndex {
        root: String,
        fields: Vec<String>,
        index: Operand,
    },
    /// Dereferences a typed mutable pointer (`*ptr`).
    DerefPtr(Operand),
    /// Volatile MMIO read `(*(volatile <val_ty> *)(ptr))` (E1-bis).
    VolatileRead {
        ptr: Operand,
        val_ty: MirType,
    },
    /// Three-state explicit arithmetic intrinsic (`@sat_*`, `@wrap_*`, `@checked_*`, #43 P3.1 / #35 E5).
    ArithIntrinsic {
        op: ArithIntrinsicOp,
        int_ty: MirType,
        args: Vec<Operand>,
    },
    /// Bitfield extract `((int_ty)fmx_bf_get(raw, offset, width))` (`#43` P3.2).
    BitfieldGet {
        raw: Operand,
        offset: Operand,
        width: Operand,
        int_ty: MirType,
    },
    /// Bitfield insert `((int_ty)fmx_bf_set(raw, offset, width, val))` (`#43` P3.2).
    BitfieldSet {
        raw: Operand,
        offset: Operand,
        width: Operand,
        val: Operand,
        int_ty: MirType,
    },
    /// Initializes a fixed-size array from an explicit list of element operands `[e0, e1, ...]`.
    ArrayLit(Vec<Operand>),
    /// Initializes a fixed-size array by repeating a single value `[val; N]`.
    ArrayRepeat {
        value: Operand,
        len: usize,
    },
    /// Takes the address of a Fermix or `extern "C"` function as an erased `void *`.
    FnAddr(String),
    /// Calls a function returning a non-unit value.
    Call {
        target: CallTarget,
        args: Vec<Operand>,
    },
}

/// Three-state explicit integer arithmetic intrinsic operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithIntrinsicOp {
    SatAdd,
    SatSub,
    SatMul,
    SatClamp,
    WrapAdd,
    WrapSub,
    WrapMul,
    CheckedAdd,
    CheckedSub,
    CheckedMul,
    CheckedDiv,
}

impl ArithIntrinsicOp {
    pub fn c_helper_prefix(self) -> &'static str {
        match self {
            Self::SatAdd => "fmx_sat_add_",
            Self::SatSub => "fmx_sat_sub_",
            Self::SatMul => "fmx_sat_mul_",
            Self::SatClamp => "fmx_sat_clamp_",
            Self::WrapAdd => "fmx_wrap_add_",
            Self::WrapSub => "fmx_wrap_sub_",
            Self::WrapMul => "fmx_wrap_mul_",
            Self::CheckedAdd => "fmx_checked_add_",
            Self::CheckedSub => "fmx_checked_sub_",
            Self::CheckedMul => "fmx_checked_mul_",
            Self::CheckedDiv => "fmx_checked_div_",
        }
    }
}

/// Sequential statement inside a MIR basic block.
#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    Assign {
        dst: String,
        rvalue: Rvalue,
    },
    FrozenFieldSet {
        dst_struct: String,
        field: String,
        value: Operand,
    },
    FrozenFieldIndexSet {
        dst_struct: String,
        field: String,
        index: Operand,
        value: Operand,
    },
    ArraySet {
        dst_array: String,
        index: Operand,
        value: Operand,
    },
    /// Bounds-checked element store into a `(ptr, len)` slice (traps on out-of-bounds).
    SliceSet {
        dst_slice: String,
        index: Operand,
        value: Operand,
    },
    /// Scoped structured concurrency block (`parallel { ... }`, ADR-12).
    /// All branches execute and join before exiting the block.
    Parallel {
        branches: Vec<Vec<Statement>>,
    },
    /// Structured counted loop `for var in start..end { body }` preserving
    /// high-level iteration structure for SIMD auto-vectorization.
    ForRange {
        var: String,
        start: Operand,
        end: Operand,
        body: Vec<Statement>,
    },
    /// Exits the innermost enclosing loop (`break;`).
    Break,
    /// Continues to the next iteration of the innermost enclosing loop (`continue;`).
    Continue,
    /// Mutates a concrete field of a `resilient struct` inside its defining library.
    ResilientLocalFieldSet {
        self_ptr: Operand,
        struct_name: String,
        field: String,
        value: Operand,
    },
    /// Mutates a public field of an imported `resilient struct` via its exported ABI setter.
    ResilientExternFieldSet {
        handle: Operand,
        struct_name: String,
        field: String,
        value: Operand,
    },
    /// Destroys and frees a `resilient struct` handle via its `ValueWitnessTable`.
    ResilientDestroy {
        handle: Operand,
        struct_name: String,
    },
    /// Fermix `where` contract assertion: traps immediately if `condition` is false.
    WhereTrap {
        condition: Operand,
        message: String,
    },
    /// Zero-cost static metadata proving `slice.len >= min_len` (from `where requires`).
    AssumeSliceMinLen {
        slice: String,
        min_len: usize,
    },
    /// Zero-cost static metadata proving `0 <= idx < slice.len` (from `where requires`).
    AssumeSliceIdxLt {
        idx: String,
        slice: String,
    },
    /// Calls a function ignoring its return value (or returning `Unit`).
    CallVoid {
        target: CallTarget,
        args: Vec<Operand>,
    },
    /// Invokes a void-returning method dynamically through a `dyn Interface` witness table.
    DynCallVoid {
        receiver: Operand,
        interface_name: String,
        method: String,
        args: Vec<Operand>,
    },
    /// Stores a value through a typed mutable pointer (`*ptr = value;`).
    PtrStore {
        ptr: Operand,
        value: Operand,
    },
    /// Volatile MMIO write `(*(volatile <val_ty> *)(ptr) = (value));` (E1-bis).
    VolatileWrite {
        ptr: Operand,
        val_ty: MirType,
        value: Operand,
    },
    /// Prints `<label>=<value>\n` to stdout for deterministic observable output.
    PrintLine {
        label: String,
        value: Operand,
        ty: MirType,
    },
}

/// Control-flow terminator of a basic block.
#[derive(Debug, Clone, PartialEq)]
pub enum Terminator {
    Goto(String),
    Branch {
        cond: Operand,
        then_bb: String,
        else_bb: String,
    },
    /// Multi-way branch on the `.tag` discriminant of a tagged `enum` scrutinee.
    SwitchTag {
        scrutinee: Operand,
        cases: Vec<(u32, String)>,
        default_bb: String,
    },
    /// Multi-way branch on a scalar integer or `bool` scrutinee.
    SwitchInt {
        scrutinee: Operand,
        cases: Vec<(i64, String)>,
        default_bb: String,
    },
    Return(Option<Operand>),
    Trap(String),
}

/// Basic block in a MIR function.
#[derive(Debug, Clone, PartialEq)]
pub struct BasicBlock {
    pub label: String,
    pub statements: Vec<Statement>,
    pub terminator: Terminator,
}

/// Function parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirParam {
    pub name: String,
    pub ty: MirType,
    /// When `true`, lowered to an exclusive non-aliasing `T *restrict` pointer in C23.
    pub is_inout: bool,
}

impl MirParam {
    /// Creates a standard by-value parameter (`is_inout = false`).
    pub fn new(name: impl Into<String>, ty: MirType) -> Self {
        Self {
            name: name.into(),
            ty,
            is_inout: false,
        }
    }

    /// Creates an exclusive non-aliasing `inout` parameter (`is_inout = true`).
    pub fn inout(name: impl Into<String>, ty: MirType) -> Self {
        Self {
            name: name.into(),
            ty,
            is_inout: true,
        }
    }
}

/// Local variable declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirLocal {
    pub name: String,
    pub ty: MirType,
    /// When `true`, omits blind `= {0}` zero-initialization in C23 (e.g. `UninitBuf`).
    pub uninit: bool,
    /// When `true`, allocates the local on the heap with 64-byte alignment via
    /// `aligned_alloc(64, ...)` and automatically frees it before function return.
    pub heap_aligned: bool,
}

impl MirLocal {
    /// Creates a zero-initialized local variable (`uninit = false`, `heap_aligned = false`).
    pub fn new(name: impl Into<String>, ty: MirType) -> Self {
        Self {
            name: name.into(),
            ty,
            uninit: false,
            heap_aligned: false,
        }
    }

    /// Creates an uninitialized local buffer (`uninit = true`, `heap_aligned = false`),
    /// avoiding redundant `= {0}` zeroing.
    pub fn uninit_buf(name: impl Into<String>, ty: MirType) -> Self {
        Self {
            name: name.into(),
            ty,
            uninit: true,
            heap_aligned: false,
        }
    }

    /// Creates a 64-byte aligned heap-allocated local (`uninit = false`, `heap_aligned = true`).
    pub fn heap_aligned(name: impl Into<String>, ty: MirType) -> Self {
        Self {
            name: name.into(),
            ty,
            uninit: false,
            heap_aligned: true,
        }
    }
}

/// Linkage visibility of a MIR function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Linkage {
    /// Module-private (`static` in C23).
    Internal,
    /// Exported via deterministic Fermix ABI mangled symbol (`fermix_v1__...`).
    Exported,
    /// Native process entry point (`int main(void)`).
    EntryMain,
    /// Built-in unit test function executed by `CodegenOptions::test_harness`.
    Test,
}

/// MIR function definition.
#[derive(Debug, Clone, PartialEq)]
pub struct MirFunction {
    pub name: String,
    pub linkage: Linkage,
    /// When `true`, exported with unmangled C ABI symbol linkage (`export "C"`).
    pub export_c: bool,
    pub params: Vec<MirParam>,
    pub ret_ty: MirType,
    pub locals: Vec<MirLocal>,
    pub blocks: Vec<BasicBlock>,
}

impl MirFunction {
    /// Returns `true` if this function is a built-in unit test (`Linkage::Test`).
    pub fn is_test(&self) -> bool {
        self.linkage == Linkage::Test
    }

    /// Convenience constructor for a built-in unit test function returning `bool` (`true` = pass).
    pub fn new_test(
        name: impl Into<String>,
        locals: Vec<MirLocal>,
        blocks: Vec<BasicBlock>,
    ) -> Self {
        Self {
            name: name.into(),
            linkage: Linkage::Test,
            export_c: false,
            params: Vec::new(),
            ret_ty: MirType::Bool,
            locals,
            blocks,
        }
    }
}

/// Alias for [`MirFunction`].
pub type MirFn = MirFunction;

/// Single variant of a tagged `enum` in MIR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirEnumVariant {
    pub name: String,
    pub tag: u32,
    pub payload: Vec<(String, MirType)>,
}

/// Tagged `enum` definition lowered to a C23 `{ uint32_t tag; union { ... } payload; }` struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirEnumDef {
    pub name: String,
    pub variants: Vec<MirEnumVariant>,
}

/// Method signature entry in a [`MirInterfaceDef`] witness table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirInterfaceMethod {
    pub name: String,
    /// Parameter types following the implicit `void *self` receiver.
    pub params: Vec<MirType>,
    pub ret_ty: MirType,
}

/// Interface definition lowered to a C23 vtable struct and fat pointer `{ void *data; const Vtable *vtable; }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirInterfaceDef {
    pub name: String,
    pub methods: Vec<MirInterfaceMethod>,
}

/// Static witness table binding a concrete type's methods to an interface vtable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirWitnessTable {
    pub interface_name: String,
    pub concrete_type: String,
    /// `(method_name, local_fn_name)` entries matching `MirInterfaceDef::methods`.
    pub method_impls: Vec<(String, String)>,
}

/// Unmangled foreign C ABI function declaration (`extern "C" fn ...;`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirExternFn {
    pub name: String,
    pub params: Vec<MirParam>,
    pub ret_ty: MirType,
}

/// Concrete `resilient struct` defined and exported by this module.
#[derive(Debug, Clone, PartialEq)]
pub struct ResilientStructMir {
    pub def: StructDef,
    /// Optional default field initializers applied inside `init_default`.
    pub default_inits: Vec<(String, ConstValue)>,
    /// Original MIR types for each field (used to cascade `Drop` in VWT `destroy`).
    pub field_mir_types: Vec<(String, MirType)>,
}

/// Opaque declaration of a `resilient struct` imported from an external `.so`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternResilientDecl {
    pub module: String,
    pub name: String,
    pub abi_version: AbiVersion,
    /// Public fields accessible via exported getter/setter symbols (no offsets known!).
    pub public_fields: Vec<(String, MirType)>,
}

/// External function imported from another module / `.so`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternFunctionDecl {
    pub module: String,
    pub name: String,
    pub abi_version: AbiVersion,
    pub params: Vec<MirType>,
    pub ret_ty: MirType,
}

/// Complete compilation unit in Fermix MIR.
#[derive(Debug, Clone, PartialEq)]
pub struct MirModule {
    pub name: String,
    pub abi_version: AbiVersion,
    pub frozen_structs: Vec<StructDef>,
    pub enums: Vec<MirEnumDef>,
    pub interfaces: Vec<MirInterfaceDef>,
    pub witness_tables: Vec<MirWitnessTable>,
    pub resilient_structs: Vec<ResilientStructMir>,
    pub extern_resilient_structs: Vec<ExternResilientDecl>,
    pub extern_functions: Vec<ExternFunctionDecl>,
    /// Unmangled foreign C ABI declarations (`extern "C"`).
    pub extern_fns: Vec<MirExternFn>,
    pub functions: Vec<MirFunction>,
    /// Optional extra function names registered for execution by `CodegenOptions::test_harness`.
    pub test_functions: Vec<String>,
}

impl MirModule {
    pub fn new(name: impl Into<String>, abi_version: AbiVersion) -> Self {
        Self {
            name: name.into(),
            abi_version,
            frozen_structs: Vec::new(),
            enums: Vec::new(),
            interfaces: Vec::new(),
            witness_tables: Vec::new(),
            resilient_structs: Vec::new(),
            extern_resilient_structs: Vec::new(),
            extern_functions: Vec::new(),
            extern_fns: Vec::new(),
            functions: Vec::new(),
            test_functions: Vec::new(),
        }
    }
}
