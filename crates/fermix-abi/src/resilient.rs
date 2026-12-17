//! `ValueWitnessTable` metadata descriptors and runtime ABI table for `resilient struct`
//! ABI stability.
//!
//! A `resilient struct` hides its concrete size, alignment, and field offsets behind
//! a runtime `ValueWitnessTable` exported by the defining dynamic library (`.so`).
//! Adding, removing, or reordering private fields in a newer library version updates
//! the `.so`'s `ValueWitnessTable` and accessor functions without breaking pre-compiled
//! client binaries.
//!
//! ## ABI Layout (`FermixValueWitnessTable`, v1.1+)
//!
//! Version 1.1 appends P2 move witnesses (`init_with_take` and `assign_with_take`)
//! after `destroy` to preserve binary prefix compatibility with v1.0 tables while
//! enabling zero-copy cross-dylib `sink` ownership transfers:
//! - `init_with_take(dst, src)`: initializes uninitialized `dst` by taking ownership
//!   from initialized `src`, leaving `src` logically uninitialized (caller must not
//!   run `destroy` on `src`).
//! - `assign_with_take(dst, src)`: destroys the existing value in `dst` and moves
//!   `src` into `dst`, leaving `src` logically uninitialized (no-op if `dst == src`).

use crate::layout::{FrozenStructLayout, LayoutError, compute_fields_layout};
use crate::mangle::{AbiVersion, SymbolKey, SymbolKind, mangle_symbol};
use crate::types::{AbiType, FieldVisibility, StructDef, StructResilience, TargetAbi};

/// ASCII magic `"FMX1"` (`0x464D_5831`) embedded in every `ValueWitnessTable`.
pub const FERMIX_VWT_MAGIC: u32 = 0x464D_5831;

/// Minimum `ValueWitnessTable` ABI version that includes P2 move witnesses
/// (`init_with_take` and `assign_with_take`).
pub const FERMIX_VWT_MOVE_WITNESS_ABI_VERSION: AbiVersion = AbiVersion::V1_1;

/// ABI function pointer type for default-initializing a resilient value in-place.
pub type InitDefaultFn = unsafe extern "C" fn(dst: *mut u8);

/// ABI function pointer type for copy-initializing a resilient value from `src` into `dst`.
pub type InitWithCopyFn = unsafe extern "C" fn(dst: *mut u8, src: *const u8);

/// ABI function pointer type for copy-assigning a resilient value from `src` into `dst`.
pub type AssignWithCopyFn = unsafe extern "C" fn(dst: *mut u8, src: *const u8);

/// ABI function pointer type for destroying an initialized resilient value in-place.
pub type DestroyFn = unsafe extern "C" fn(ptr: *mut u8);

/// ABI function pointer type for move-initializing `dst` by taking ownership from `src`.
///
/// After the call returns, `dst` holds an initialized value and `src` is logically
/// uninitialized (the caller must not invoke `destroy` on `src`).
pub type InitWithTakeFn = unsafe extern "C" fn(dst: *mut u8, src: *mut u8);

/// ABI function pointer type for move-assigning `src` into already-initialized `dst`.
///
/// Destroys the previous value in `dst` and transfers ownership from `src` into `dst`,
/// leaving `src` logically uninitialized. Self-move (`dst == src`) is a no-op.
pub type AssignWithTakeFn = unsafe extern "C" fn(dst: *mut u8, src: *mut u8);

/// Bitflags describing runtime value semantics for a `resilient struct`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ValueWitnessFlags(pub u32);

impl ValueWitnessFlags {
    pub const RESILIENT: u32 = 1 << 0;
    pub const TRIVIALLY_COPYABLE: u32 = 1 << 1;
    pub const HAS_DESTRUCTOR: u32 = 1 << 2;
    /// Indicates that the runtime `FermixValueWitnessTable` populates the P2 move
    /// witnesses (`init_with_take` and `assign_with_take`).
    pub const HAS_MOVE_WITNESSES: u32 = 1 << 3;

    pub const fn new(bits: u32) -> Self {
        Self(bits)
    }

    pub const fn contains(self, flag: u32) -> bool {
        (self.0 & flag) == flag
    }
}

/// Runtime `#[repr(C)]` ValueWitnessTable matching the exact C23/C++23 `fermix_vwt_t`
/// and Rust FFI `FermixValueWitnessTable` binary layout.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FermixValueWitnessTable {
    pub magic: u32,
    pub abi_major: u16,
    pub abi_minor: u16,
    pub size: usize,
    pub stride: usize,
    pub align: usize,
    pub flags: u32,
    pub init_default: Option<InitDefaultFn>,
    pub init_with_copy: Option<InitWithCopyFn>,
    pub assign_with_copy: Option<AssignWithCopyFn>,
    pub destroy: Option<DestroyFn>,
    pub init_with_take: Option<InitWithTakeFn>,
    pub assign_with_take: Option<AssignWithTakeFn>,
}

impl FermixValueWitnessTable {
    /// Constructs a runtime `FermixValueWitnessTable` for any Rust type `T: Default + Clone`,
    /// wiring default copy/destroy witnesses and zero-copy bitwise move witnesses
    /// (`trivial_init_with_take::<T>` and `trivial_assign_with_take::<T>`).
    pub const fn for_type<T: Default + Clone>(abi_version: AbiVersion) -> Self {
        let raw_size = core::mem::size_of::<T>();
        let size = if raw_size == 0 { 1 } else { raw_size };
        let align = core::mem::align_of::<T>();
        let stride = crate::layout::align_up(size, align);
        let mut flags = ValueWitnessFlags::RESILIENT | ValueWitnessFlags::HAS_MOVE_WITNESSES;
        if core::mem::needs_drop::<T>() {
            flags |= ValueWitnessFlags::HAS_DESTRUCTOR;
        } else {
            flags |= ValueWitnessFlags::TRIVIALLY_COPYABLE;
        }
        Self {
            magic: FERMIX_VWT_MAGIC,
            abi_major: abi_version.major,
            abi_minor: abi_version.minor,
            size,
            stride,
            align,
            flags,
            init_default: Some(default_init_default::<T>),
            init_with_copy: Some(default_init_with_copy::<T>),
            assign_with_copy: Some(default_assign_with_copy::<T>),
            destroy: Some(default_destroy::<T>),
            init_with_take: Some(trivial_init_with_take::<T>),
            assign_with_take: Some(trivial_assign_with_take::<T>),
        }
    }

    /// Returns `true` if this table advertises P2 move witnesses (`init_with_take` and
    /// `assign_with_take`).
    pub const fn has_move_witnesses(&self) -> bool {
        ValueWitnessFlags::new(self.flags).contains(ValueWitnessFlags::HAS_MOVE_WITNESSES)
            && self.init_with_take.is_some()
            && self.assign_with_take.is_some()
    }

    /// Invokes `init_with_take(dst, src)` if present, falling back to bitwise copy
    /// (for trivially copyable types) or `init_with_copy` + `destroy` for older tables.
    ///
    /// # Safety
    /// - `dst` must point to valid, properly aligned, uninitialized storage of at least
    ///   `self.size` bytes.
    /// - `src` must point to a valid, properly aligned, initialized value of this type.
    /// - `dst` and `src` must not overlap.
    pub unsafe fn call_init_with_take(&self, dst: *mut u8, src: *mut u8) {
        if dst == src {
            return;
        }
        if let Some(f) = self.init_with_take {
            unsafe { f(dst, src) };
            return;
        }
        if ValueWitnessFlags::new(self.flags).contains(ValueWitnessFlags::TRIVIALLY_COPYABLE) {
            unsafe { core::ptr::copy_nonoverlapping(src, dst, self.size) };
            return;
        }
        if let Some(copy_fn) = self.init_with_copy {
            unsafe { copy_fn(dst, src) };
        }
        if let Some(destroy_fn) = self.destroy {
            unsafe { destroy_fn(src) };
        }
    }

    /// Invokes `assign_with_take(dst, src)` if present, falling back to bitwise copy
    /// (for trivially copyable types) or `assign_with_copy` + `destroy` for older tables.
    /// Self-assignment (`dst == src`) is a no-op.
    ///
    /// # Safety
    /// - `dst` and `src` must point to valid, properly aligned, initialized values of
    ///   this type (or be equal for a no-op self-move).
    /// - If `dst != src`, `dst` and `src` must not overlap.
    pub unsafe fn call_assign_with_take(&self, dst: *mut u8, src: *mut u8) {
        if dst == src {
            return;
        }
        if let Some(f) = self.assign_with_take {
            unsafe { f(dst, src) };
            return;
        }
        if ValueWitnessFlags::new(self.flags).contains(ValueWitnessFlags::TRIVIALLY_COPYABLE) {
            unsafe { core::ptr::copy_nonoverlapping(src, dst, self.size) };
            return;
        }
        if let Some(assign_fn) = self.assign_with_copy {
            unsafe { assign_fn(dst, src) };
        }
        if let Some(destroy_fn) = self.destroy {
            unsafe { destroy_fn(src) };
        }
    }
}

/// Default `init_default` witness for any Rust `T: Default`.
///
/// # Safety
/// `dst` must be valid, properly aligned, writable memory for `T`.
pub unsafe extern "C" fn default_init_default<T: Default>(dst: *mut u8) {
    unsafe {
        dst.cast::<T>().write(T::default());
    }
}

/// Default `init_with_copy` witness for any Rust `T: Clone`.
///
/// # Safety
/// `dst` must be valid, aligned uninitialized memory for `T`; `src` must point to an
/// initialized `T`.
pub unsafe extern "C" fn default_init_with_copy<T: Clone>(dst: *mut u8, src: *const u8) {
    unsafe {
        let cloned = (&*src.cast::<T>()).clone();
        dst.cast::<T>().write(cloned);
    }
}

/// Default `assign_with_copy` witness for any Rust `T: Clone`.
///
/// # Safety
/// `dst` and `src` must point to valid, aligned, initialized `T` values.
pub unsafe extern "C" fn default_assign_with_copy<T: Clone>(dst: *mut u8, src: *const u8) {
    if core::ptr::eq(dst.cast_const(), src) {
        return;
    }
    unsafe {
        (*dst.cast::<T>()).clone_from(&*src.cast::<T>());
    }
}

/// Default `destroy` witness for any Rust `T`.
///
/// # Safety
/// `ptr` must point to a valid, aligned, initialized `T`.
pub unsafe extern "C" fn default_destroy<T>(ptr: *mut u8) {
    unsafe {
        core::ptr::drop_in_place(ptr.cast::<T>());
    }
}

/// Zero-copy bitwise `init_with_take` move witness for any Rust type `T`.
///
/// Transfers ownership of `T` from `src` into uninitialized `dst` without invoking
/// `Clone` or `Drop`. Leaves `src` logically uninitialized.
///
/// # Safety
/// - `dst` must point to valid, aligned, uninitialized storage for `T`.
/// - `src` must point to a valid, aligned, initialized `T`.
/// - `dst` and `src` must not overlap.
pub unsafe extern "C" fn trivial_init_with_take<T>(dst: *mut u8, src: *mut u8) {
    if dst == src {
        return;
    }
    unsafe {
        let val = core::ptr::read(src.cast::<T>());
        core::ptr::write(dst.cast::<T>(), val);
    }
}

/// Zero-copy bitwise `assign_with_take` move witness for any Rust type `T`.
///
/// Drops the existing value at `dst` and transfers ownership of `T` from `src` into
/// `dst` without invoking `Clone`. Leaves `src` logically uninitialized.
/// Self-assignment (`dst == src`) is a no-op.
///
/// # Safety
/// - `dst` and `src` must point to valid, aligned, initialized `T` values.
/// - If `dst != src`, `dst` and `src` must not overlap.
pub unsafe extern "C" fn trivial_assign_with_take<T>(dst: *mut u8, src: *mut u8) {
    if dst == src {
        return;
    }
    unsafe {
        core::ptr::drop_in_place(dst.cast::<T>());
        let val = core::ptr::read(src.cast::<T>());
        core::ptr::write(dst.cast::<T>(), val);
    }
}

/// Stable ABI descriptor for a single public field exposed by a `resilient struct`.
///
/// Notice that `concrete_offset` is known to the defining library when emitting
/// the `.so`, while external callers access the field strictly via `getter_symbol`
/// and `setter_symbol` (or runtime witness lookup), never hardcoding `concrete_offset`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResilientFieldDescriptor {
    pub name: String,
    pub ty: AbiType,
    /// Library-private concrete byte offset in this build of the library.
    pub concrete_offset: usize,
    /// Stable mangled getter symbol exported by the library.
    pub getter_symbol: String,
    /// Stable mangled setter symbol exported by the library.
    pub setter_symbol: String,
}

/// Complete metadata descriptor for a `resilient struct`'s `ValueWitnessTable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueWitnessTable {
    pub magic: u32,
    pub abi_version: AbiVersion,
    pub module: String,
    pub name: String,
    /// Exported symbol returning `const FermixValueWitnessTable*`.
    pub vwt_symbol: String,
    /// Concrete runtime size in bytes for this library version (at least 1 for C23 storage).
    pub size: usize,
    /// Concrete runtime array stride in bytes.
    pub stride: usize,
    /// Concrete runtime alignment in bytes.
    pub align: usize,
    pub flags: ValueWitnessFlags,
    /// Exported witness lifecycle symbols.
    pub init_default_symbol: String,
    pub init_with_copy_symbol: String,
    pub assign_with_copy_symbol: String,
    pub destroy_symbol: String,
    /// Exported P2 move witness symbols for zero-copy cross-dylib `sink` transfers.
    pub init_with_take_symbol: String,
    pub assign_with_take_symbol: String,
    /// Public fields exposed across the ABI boundary.
    pub public_fields: Vec<ResilientFieldDescriptor>,
    /// Full concrete layout (used only inside the defining library).
    pub concrete_layout: FrozenStructLayout,
}

/// Builds a `ValueWitnessTable` metadata descriptor for a `resilient struct`.
///
/// Uses major-epoch symbol mangling (`pin_minor_version = false`) so minor
/// ABI-compatible releases (e.g. v1.0 -> v1.1 with added private fields) export
/// identical symbol names while updating runtime `size`, `align`, and field offsets.
pub fn build_value_witness_table(
    def: &StructDef,
    abi_version: AbiVersion,
    target: &TargetAbi,
) -> Result<ValueWitnessTable, LayoutError> {
    build_value_witness_table_with_destructor(def, abi_version, target, false)
}

/// Builds a `ValueWitnessTable` metadata descriptor for a `resilient struct`,
/// optionally marking `ValueWitnessFlags::HAS_DESTRUCTOR` when the type
/// implements `Drop` (ADR-01).
pub fn build_value_witness_table_with_destructor(
    def: &StructDef,
    abi_version: AbiVersion,
    target: &TargetAbi,
    has_destructor: bool,
) -> Result<ValueWitnessTable, LayoutError> {
    if def.resilience != StructResilience::Resilient {
        return Err(LayoutError::ResilientTypeNotInlineable {
            struct_name: def.name.clone(),
            detail: "struct is marked `frozen`; ValueWitnessTable is only for `resilient` structs"
                .to_string(),
        });
    }

    let concrete_layout = compute_fields_layout(&def.module, &def.name, &def.fields, target)?;
    let module_segments: Vec<String> = def
        .module
        .split("::")
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    let make_key = |sym_name: String, sig: String, kind: SymbolKind| SymbolKey {
        module_path: module_segments.clone(),
        name: sym_name,
        abi_version,
        pin_minor_version: false,
        signature: sig,
        kind,
    };

    let vwt_symbol = mangle_symbol(&make_key(
        format!("{}_vwt", def.name),
        format!("()->ptr<vwt:{}>", def.name),
        SymbolKind::ValueWitnessTable,
    ));
    let init_default_symbol = mangle_symbol(&make_key(
        format!("{}_init_default", def.name),
        format!("(ptr<{}>)->unit", def.name),
        SymbolKind::ResilientInit,
    ));
    let init_with_copy_symbol = mangle_symbol(&make_key(
        format!("{}_init_with_copy", def.name),
        format!("(ptr<{}>,ptr<{}>)->unit", def.name, def.name),
        SymbolKind::ResilientCopy,
    ));
    let assign_with_copy_symbol = mangle_symbol(&make_key(
        format!("{}_assign_with_copy", def.name),
        format!("(ptr<{}>,ptr<{}>)->unit", def.name, def.name),
        SymbolKind::ResilientAssign,
    ));
    let destroy_symbol = mangle_symbol(&make_key(
        format!("{}_destroy", def.name),
        format!("(ptr<{}>)->unit", def.name),
        SymbolKind::ResilientDestroy,
    ));
    let init_with_take_symbol = mangle_symbol(&make_key(
        format!("{}_init_with_take", def.name),
        format!("(mut_ptr<{}>,mut_ptr<{}>)->unit", def.name, def.name),
        SymbolKind::ResilientInitWithTake,
    ));
    let assign_with_take_symbol = mangle_symbol(&make_key(
        format!("{}_assign_with_take", def.name),
        format!("(mut_ptr<{}>,mut_ptr<{}>)->unit", def.name, def.name),
        SymbolKind::ResilientAssignWithTake,
    ));

    let mut public_fields = Vec::new();
    for field in &concrete_layout.fields {
        if field.visibility != FieldVisibility::Public {
            continue;
        }
        let ty_fp = field.ty.fingerprint();
        let getter_symbol = mangle_symbol(&make_key(
            format!("{}_get_{}", def.name, field.name),
            format!("(ptr<{}>)->{ty_fp}", def.name),
            SymbolKind::ResilientFieldGetter,
        ));
        let setter_symbol = mangle_symbol(&make_key(
            format!("{}_set_{}", def.name, field.name),
            format!("(ptr<{}>,{ty_fp})->unit", def.name),
            SymbolKind::ResilientFieldSetter,
        ));
        public_fields.push(ResilientFieldDescriptor {
            name: field.name.clone(),
            ty: field.ty.clone(),
            concrete_offset: field.offset,
            getter_symbol,
            setter_symbol,
        });
    }

    let runtime_size = concrete_layout.c_storage_size();
    let runtime_stride = crate::layout::align_up(runtime_size, concrete_layout.align);

    let base_flags = if has_destructor {
        ValueWitnessFlags::RESILIENT | ValueWitnessFlags::HAS_DESTRUCTOR
    } else {
        ValueWitnessFlags::RESILIENT | ValueWitnessFlags::TRIVIALLY_COPYABLE
    };

    Ok(ValueWitnessTable {
        magic: FERMIX_VWT_MAGIC,
        abi_version,
        module: def.module.clone(),
        name: def.name.clone(),
        vwt_symbol,
        size: runtime_size,
        stride: runtime_stride,
        align: concrete_layout.align,
        flags: ValueWitnessFlags::new(base_flags | ValueWitnessFlags::HAS_MOVE_WITNESSES),
        init_default_symbol,
        init_with_copy_symbol,
        assign_with_copy_symbol,
        destroy_symbol,
        init_with_take_symbol,
        assign_with_take_symbol,
        public_fields,
        concrete_layout,
    })
}
