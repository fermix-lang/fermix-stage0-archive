use fermix_abi::{
    AbiType, AbiVersion, FieldDef, FieldVisibility, LayoutError, PrimitiveType, StructDef,
    StructResilience, SymbolKey, SymbolKind, TargetAbi, ValueWitnessFlags,
    build_value_witness_table, compute_frozen_layout, compute_result_layout, compute_slice_layout,
    mangle_symbol, parse_mangled_symbol, sha256_hex_16,
};

#[test]
fn frozen_struct_alignment_padding_and_offsets() {
    let target = TargetAbi::x86_64_sysv();
    // Fields: u8 (offset 0, size 1) + 7 bytes padding -> i64 (offset 8, size 8)
    //       -> u16 (offset 16, size 2) + 2 bytes padding -> u32 (offset 20, size 4)
    //       -> u8 (offset 24, size 1) + 7 bytes tail padding -> total size 32, align 8.
    let def = StructDef {
        module: "geom".to_string(),
        name: "Packet".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![
            FieldDef::public("tag", AbiType::Primitive(PrimitiveType::U8)),
            FieldDef::public("timestamp", AbiType::Primitive(PrimitiveType::I64)),
            FieldDef::public("flags", AbiType::Primitive(PrimitiveType::U16)),
            FieldDef::public("crc", AbiType::Primitive(PrimitiveType::U32)),
            FieldDef::public("tail_byte", AbiType::Primitive(PrimitiveType::U8)),
        ],
    };

    let layout = compute_frozen_layout(&def, &target).expect("frozen layout");
    assert_eq!(layout.align, 8);
    assert_eq!(layout.size, 32);
    assert_eq!(layout.stride, 32);
    assert_eq!(layout.tail_padding, 7);

    assert_eq!(layout.field_offset("tag"), Some(0));
    assert_eq!(layout.field("tag").unwrap().padding_before, 0);

    assert_eq!(layout.field_offset("timestamp"), Some(8));
    assert_eq!(layout.field("timestamp").unwrap().padding_before, 7);

    assert_eq!(layout.field_offset("flags"), Some(16));
    assert_eq!(layout.field("flags").unwrap().padding_before, 0);

    assert_eq!(layout.field_offset("crc"), Some(20));
    assert_eq!(layout.field("crc").unwrap().padding_before, 2);

    assert_eq!(layout.field_offset("tail_byte"), Some(24));
    assert_eq!(layout.field("tail_byte").unwrap().padding_before, 0);
}

#[test]
fn nested_frozen_struct_and_slice_and_result_layouts() {
    let target = TargetAbi::x86_64_sysv();

    let slice_layout = compute_slice_layout(&target);
    assert_eq!(slice_layout.ptr_offset, 0);
    assert_eq!(slice_layout.len_offset, 8);
    assert_eq!(slice_layout.size, 16);
    assert_eq!(slice_layout.align, 8);

    // Register-friendly Result<i64, u32>: tag(1) + pad(7) + payload(8) = 16 bytes <= 16.
    let res_ok = compute_result_layout(
        &AbiType::Primitive(PrimitiveType::I64),
        &AbiType::Primitive(PrimitiveType::U32),
        &target,
    )
    .expect("result layout");
    assert_eq!(res_ok.tag_offset, 0);
    assert_eq!(res_ok.payload_offset, 8);
    assert_eq!(res_ok.size, 16);
    assert_eq!(res_ok.align, 8);
    assert!(res_ok.is_register_friendly);

    // Large Result<[u64; 4], u32>: payload 32 bytes -> total 40 bytes -> not two-register.
    let res_large = compute_result_layout(
        &AbiType::Array {
            elem: Box::new(AbiType::Primitive(PrimitiveType::U64)),
            len: 4,
        },
        &AbiType::Primitive(PrimitiveType::U32),
        &target,
    )
    .expect("large result layout");
    assert_eq!(res_large.size, 40);
    assert!(!res_large.is_register_friendly);

    // Rejects embedding a resilient struct by value in a frozen struct.
    let bad_frozen = StructDef {
        module: "bad".to_string(),
        name: "Wrapper".to_string(),
        resilience: StructResilience::Frozen,
        fields: vec![FieldDef::public(
            "inner",
            AbiType::ResilientRef {
                module: "bank".to_string(),
                name: "Account".to_string(),
            },
        )],
    };
    let err = compute_frozen_layout(&bad_frozen, &target).unwrap_err();
    assert!(matches!(
        err,
        LayoutError::ResilientTypeNotInlineable { .. }
    ));
}

#[test]
fn resilient_vwt_preserves_symbols_across_minor_evolution() {
    let target = TargetAbi::x86_64_sysv();

    let v1_0_def = StructDef {
        module: "bank::core".to_string(),
        name: "Account".to_string(),
        resilience: StructResilience::Resilient,
        fields: vec![
            FieldDef::public("id", AbiType::Primitive(PrimitiveType::U64)),
            FieldDef::public("balance", AbiType::Primitive(PrimitiveType::I64)),
        ],
    };

    let v1_1_def = StructDef {
        module: "bank::core".to_string(),
        name: "Account".to_string(),
        resilience: StructResilience::Resilient,
        fields: vec![
            // Private field inserted BEFORE public fields!
            FieldDef::private("audit_magic", AbiType::Primitive(PrimitiveType::U64)),
            FieldDef::public("id", AbiType::Primitive(PrimitiveType::U64)),
            FieldDef::private("internal_salt", AbiType::Primitive(PrimitiveType::U64)),
            FieldDef::public("balance", AbiType::Primitive(PrimitiveType::I64)),
        ],
    };

    let vwt_1_0 = build_value_witness_table(&v1_0_def, AbiVersion::V1_0, &target).unwrap();
    let vwt_1_1 = build_value_witness_table(&v1_1_def, AbiVersion::V1_1, &target).unwrap();

    // Runtime sizes and internal offsets evolved:
    assert_eq!(vwt_1_0.size, 16);
    assert_eq!(vwt_1_1.size, 32);
    assert_eq!(vwt_1_0.public_fields[0].concrete_offset, 0);
    assert_eq!(vwt_1_1.public_fields[0].concrete_offset, 8);
    assert_eq!(vwt_1_0.public_fields[1].concrete_offset, 8);
    assert_eq!(vwt_1_1.public_fields[1].concrete_offset, 24);

    // Exported ABI symbols remain 100% identical for seamless v1.0 -> v1.1 binary compatibility:
    assert_eq!(vwt_1_0.vwt_symbol, vwt_1_1.vwt_symbol);
    assert_eq!(vwt_1_0.init_default_symbol, vwt_1_1.init_default_symbol);
    assert_eq!(vwt_1_0.init_with_copy_symbol, vwt_1_1.init_with_copy_symbol);
    assert_eq!(
        vwt_1_0.assign_with_copy_symbol,
        vwt_1_1.assign_with_copy_symbol
    );
    assert_eq!(vwt_1_0.destroy_symbol, vwt_1_1.destroy_symbol);
    assert_eq!(vwt_1_0.init_with_take_symbol, vwt_1_1.init_with_take_symbol);
    assert_eq!(
        vwt_1_0.assign_with_take_symbol,
        vwt_1_1.assign_with_take_symbol
    );
    assert_ne!(vwt_1_0.init_with_take_symbol, vwt_1_0.init_with_copy_symbol);
    assert_ne!(
        vwt_1_0.assign_with_take_symbol,
        vwt_1_0.assign_with_copy_symbol
    );
    assert!(
        vwt_1_0
            .flags
            .contains(ValueWitnessFlags::HAS_MOVE_WITNESSES)
    );
    assert_eq!(
        vwt_1_0.public_fields[0].getter_symbol,
        vwt_1_1.public_fields[0].getter_symbol
    );
    assert_eq!(
        vwt_1_0.public_fields[1].setter_symbol,
        vwt_1_1.public_fields[1].setter_symbol
    );
    assert!(vwt_1_0.flags.contains(ValueWitnessFlags::RESILIENT));
    assert!(
        vwt_1_0
            .concrete_layout
            .fields
            .iter()
            .all(|f| f.visibility == FieldVisibility::Public)
    );
}

#[test]
fn symbol_mangler_format_determinism_and_multiversion_coexistence() {
    // Verify FIPS 180-4 SHA-256 test vector ("abc" -> ba7816bf8f01cfea...)
    assert_eq!(sha256_hex_16(b"abc"), "ba7816bf8f01cfea");

    let key_v1 = SymbolKey::exact_version(
        ["std", "math"],
        "dot_product",
        AbiVersion::V1_0,
        "(slice<f64>,slice<f64>)->f64",
        SymbolKind::Function,
    );
    let key_v1_repeat = key_v1.clone();
    let key_v2 = SymbolKey::exact_version(
        ["std", "math"],
        "dot_product",
        AbiVersion::V2_0,
        "(slice<f64>,slice<f64>)->f64",
        SymbolKind::Function,
    );
    let key_v1_1 = SymbolKey::exact_version(
        ["std", "math"],
        "dot_product",
        AbiVersion::V1_1,
        "(slice<f64>,slice<f64>)->f64",
        SymbolKind::Function,
    );

    let sym_v1 = mangle_symbol(&key_v1);
    let sym_v1_repeat = mangle_symbol(&key_v1_repeat);
    let sym_v2 = mangle_symbol(&key_v2);
    let sym_v1_1 = mangle_symbol(&key_v1_1);

    // Deterministic
    assert_eq!(sym_v1, sym_v1_repeat);
    // Multi-version coexistence in the same process: distinct hashes!
    assert_ne!(sym_v1, sym_v2);
    assert_ne!(sym_v1, sym_v1_1);
    assert_ne!(sym_v1_1, sym_v2);

    // Format matches fermix_v1__<module>__<name>__<hash>
    let parsed = parse_mangled_symbol(&sym_v1).expect("valid mangled symbol");
    assert_eq!(parsed.module, "std_math");
    assert_eq!(parsed.name, "dot_product");
    assert_eq!(parsed.hash.len(), 16);
}

#[test]
fn resilient_vwt_sets_has_destructor_flag_for_drop_types() {
    use fermix_abi::{
        AbiType, AbiVersion, FieldDef, PrimitiveType, StructDef, StructResilience, TargetAbi,
        ValueWitnessFlags, build_value_witness_table_with_destructor,
    };

    let def = StructDef {
        module: "io::file".to_string(),
        name: "ManagedFile".to_string(),
        resilience: StructResilience::Resilient,
        fields: vec![FieldDef::public(
            "fd",
            AbiType::Primitive(PrimitiveType::I32),
        )],
    };

    let vwt_drop = build_value_witness_table_with_destructor(
        &def,
        AbiVersion::V1_0,
        &TargetAbi::x86_64_sysv(),
        true,
    )
    .expect("vwt with destructor");
    assert!(vwt_drop.flags.contains(ValueWitnessFlags::RESILIENT));
    assert!(vwt_drop.flags.contains(ValueWitnessFlags::HAS_DESTRUCTOR));
    assert!(
        !vwt_drop
            .flags
            .contains(ValueWitnessFlags::TRIVIALLY_COPYABLE)
    );

    let vwt_trivial = build_value_witness_table_with_destructor(
        &def,
        AbiVersion::V1_0,
        &TargetAbi::x86_64_sysv(),
        false,
    )
    .expect("vwt trivial");
    assert!(
        vwt_trivial
            .flags
            .contains(ValueWitnessFlags::TRIVIALLY_COPYABLE)
    );
    assert!(
        !vwt_trivial
            .flags
            .contains(ValueWitnessFlags::HAS_DESTRUCTOR)
    );
}

#[test]
fn vwt_move_witnesses_zero_copy_init_and_assign_with_take() {
    use std::mem::MaybeUninit;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use fermix_abi::{
        FERMIX_VWT_MAGIC, FERMIX_VWT_MOVE_WITNESS_ABI_VERSION, FermixValueWitnessTable,
    };

    struct TrackedResource {
        payload: Box<u64>,
        clones: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
    }

    impl Default for TrackedResource {
        fn default() -> Self {
            Self {
                payload: Box::new(0),
                clones: Arc::new(AtomicUsize::new(0)),
                drops: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl Clone for TrackedResource {
        fn clone(&self) -> Self {
            self.clones.fetch_add(1, Ordering::SeqCst);
            Self {
                payload: Box::new(*self.payload),
                clones: Arc::clone(&self.clones),
                drops: Arc::clone(&self.drops),
            }
        }
    }

    impl Drop for TrackedResource {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    let vwt =
        FermixValueWitnessTable::for_type::<TrackedResource>(FERMIX_VWT_MOVE_WITNESS_ABI_VERSION);
    assert_eq!(vwt.magic, FERMIX_VWT_MAGIC);
    assert_eq!((vwt.abi_major, vwt.abi_minor), (1, 1));
    assert!(vwt.has_move_witnesses());
    assert!(ValueWitnessFlags::new(vwt.flags).contains(ValueWitnessFlags::HAS_DESTRUCTOR));
    assert!(ValueWitnessFlags::new(vwt.flags).contains(ValueWitnessFlags::HAS_MOVE_WITNESSES));

    let clones = Arc::new(AtomicUsize::new(0));
    let drops = Arc::new(AtomicUsize::new(0));

    let init_take = vwt.init_with_take.expect("init_with_take witness");
    let assign_take = vwt.assign_with_take.expect("assign_with_take witness");
    let destroy = vwt.destroy.expect("destroy witness");

    // 1. Test `init_with_take`: zero-copy ownership transfer into uninitialized storage.
    let mut src_slot = MaybeUninit::new(TrackedResource {
        payload: Box::new(0xDEAD_BEEF_CAFE_BABEu64),
        clones: Arc::clone(&clones),
        drops: Arc::clone(&drops),
    });
    let orig_heap_ptr: *const u64 = unsafe { &*src_slot.assume_init_ref().payload };

    let mut dst_slot = MaybeUninit::<TrackedResource>::uninit();
    unsafe {
        init_take(
            dst_slot.as_mut_ptr().cast::<u8>(),
            src_slot.as_mut_ptr().cast::<u8>(),
        );
    }

    // Zero copies, zero drops, exact same heap allocation moved!
    assert_eq!(clones.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let moved_heap_ptr: *const u64 = unsafe { &*dst_slot.assume_init_ref().payload };
    assert_eq!(moved_heap_ptr, orig_heap_ptr);
    assert_eq!(
        unsafe { *dst_slot.assume_init_ref().payload },
        0xDEAD_BEEF_CAFE_BABEu64
    );

    // 2. Test `assign_with_take`: drops old `dst`, moves `src2` without cloning.
    let mut src2_slot = MaybeUninit::new(TrackedResource {
        payload: Box::new(0x1122_3344_5566_7788u64),
        clones: Arc::clone(&clones),
        drops: Arc::clone(&drops),
    });
    let src2_heap_ptr: *const u64 = unsafe { &*src2_slot.assume_init_ref().payload };

    unsafe {
        assign_take(
            dst_slot.as_mut_ptr().cast::<u8>(),
            src2_slot.as_mut_ptr().cast::<u8>(),
        );
    }

    assert_eq!(clones.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    let assigned_heap_ptr: *const u64 = unsafe { &*dst_slot.assume_init_ref().payload };
    assert_eq!(assigned_heap_ptr, src2_heap_ptr);
    assert_eq!(
        unsafe { *dst_slot.assume_init_ref().payload },
        0x1122_3344_5566_7788u64
    );

    // 3. Test self-move `assign_with_take(dst, dst)`: must be a safe no-op.
    unsafe {
        let ptr = dst_slot.as_mut_ptr().cast::<u8>();
        assign_take(ptr, ptr);
    }
    assert_eq!(clones.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(
        unsafe { *dst_slot.assume_init_ref().payload },
        0x1122_3344_5566_7788u64
    );

    // 4. Destroy final live value: total drops = 2 (initial dst + src2), zero double-frees.
    unsafe {
        destroy(dst_slot.as_mut_ptr().cast::<u8>());
    }
    assert_eq!(clones.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 2);
}

#[test]
fn vwt_move_witnesses_fallback_on_v1_0_table_without_take_slots() {
    use std::mem::MaybeUninit;

    use fermix_abi::{
        FERMIX_VWT_MAGIC, FermixValueWitnessTable, default_assign_with_copy, default_destroy,
        default_init_default, default_init_with_copy,
    };

    // Simulate a legacy v1.0 trivially copyable VWT where `init_with_take`/`assign_with_take` are None.
    #[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
    struct Pair {
        a: u64,
        b: i64,
    }

    let legacy_vwt = FermixValueWitnessTable {
        magic: FERMIX_VWT_MAGIC,
        abi_major: 1,
        abi_minor: 0,
        size: core::mem::size_of::<Pair>(),
        stride: core::mem::size_of::<Pair>(),
        align: core::mem::align_of::<Pair>(),
        flags: ValueWitnessFlags::RESILIENT | ValueWitnessFlags::TRIVIALLY_COPYABLE,
        init_default: Some(default_init_default::<Pair>),
        init_with_copy: Some(default_init_with_copy::<Pair>),
        assign_with_copy: Some(default_assign_with_copy::<Pair>),
        destroy: Some(default_destroy::<Pair>),
        init_with_take: None,
        assign_with_take: None,
    };
    assert!(!legacy_vwt.has_move_witnesses());

    let mut src = MaybeUninit::new(Pair { a: 77, b: -99 });
    let mut dst = MaybeUninit::<Pair>::uninit();
    unsafe {
        legacy_vwt
            .call_init_with_take(dst.as_mut_ptr().cast::<u8>(), src.as_mut_ptr().cast::<u8>());
        assert_eq!(dst.assume_init_read(), Pair { a: 77, b: -99 });
    }

    let mut dst2 = MaybeUninit::new(Pair { a: 1, b: 2 });
    let mut src2 = MaybeUninit::new(Pair { a: 123, b: 456 });
    unsafe {
        legacy_vwt.call_assign_with_take(
            dst2.as_mut_ptr().cast::<u8>(),
            src2.as_mut_ptr().cast::<u8>(),
        );
        assert_eq!(dst2.assume_init_read(), Pair { a: 123, b: 456 });
    }
}
