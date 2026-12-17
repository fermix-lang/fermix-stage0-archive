//! Direct MIR-to-x86_64 System V ABI GNU Assembly Lowerer.
//!
//! Emits `.intel_syntax noprefix` assembly with DWARF `.file` / `.loc` source
//! line directives, 16-byte aligned stack frames, System V ABI register calling
//! convention (`rdi, rsi, rdx, rcx, r8, r9` -> `rax`), `inout` pointer
//! parameters, branchless `setcc`/`cmov` idioms, structured `ForRange` loops,
//! `ExternC` calls, and `PrintLine` via `printf`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use fermix_abi::{AbiVersion, SymbolKey, SymbolKind, mangle_symbol};
use fermix_codegen::{
    BinOp, CallTarget, CodegenOptions, ConstValue, EmittedUnit, Linkage, MirFunction, MirModule,
    MirType, Operand, Rvalue, Statement, Terminator, UnaryOp,
};

use crate::X86Error;

/// System V AMD64 integer argument passing registers (first 6 arguments).
const SYSV_INT_ARG_REGS: [&str; 6] = ["rdi", "rsi", "rdx", "rcx", "r8", "r9"];

/// Entry point for lowering a [`MirModule`] to x86_64 System V assembly.
pub fn emit_x86_64_module(
    module: &MirModule,
    _options: &CodegenOptions,
) -> Result<EmittedUnit, X86Error> {
    let mut ctx = EmitCtx::new(module);
    ctx.emit_all()
}

/// Information about a single stack-allocated variable (param, local, or loop var).
#[derive(Debug, Clone)]
struct SlotInfo {
    /// Positive byte offset below `rbp` (accessed as `[rbp - offset]`).
    offset: usize,
    /// MIR type of the value (for `is_inout`, the pointee type).
    ty: MirType,
    /// True when the stack slot holds a `T*` pointer rather than a direct `T`.
    is_inout: bool,
    /// True when this slot should be zero-initialized in the function prologue.
    zero_init: bool,
    /// Total byte size allocated for this slot (8 for scalars/pointers, larger for arrays).
    byte_size: usize,
}

struct EmitCtx<'a> {
    module: &'a MirModule,
    text: String,
    rodata: String,
    exported_symbols: Vec<String>,
    local_fn_symbols: HashMap<String, String>,
    local_fn_inout_params: HashMap<String, Vec<bool>>,
    extern_fn_symbols: HashMap<(String, String), String>,
    extern_c_fn_inout_params: HashMap<String, Vec<bool>>,
    rodata_strings: HashMap<String, String>,
    str_counter: usize,
    label_counter: usize,
    dwarf_line: usize,
    needs_bool_strings: bool,
    needs_trap_helper: bool,
}

impl<'a> EmitCtx<'a> {
    fn new(module: &'a MirModule) -> Self {
        let mut local_fn_symbols = HashMap::new();
        let mut local_fn_inout_params = HashMap::new();

        for func in &module.functions {
            let sym = if func.export_c && func.linkage != Linkage::EntryMain {
                sanitize_ident(&func.name)
            } else {
                match func.linkage {
                    Linkage::EntryMain => "main".to_string(),
                    Linkage::Internal => format!("fermix_local_{}", sanitize_ident(&func.name)),
                    Linkage::Test => format!("fermix_test_{}", sanitize_ident(&func.name)),
                    Linkage::Exported => {
                        let param_fps: Vec<String> = func
                            .params
                            .iter()
                            .map(|p| {
                                if p.is_inout {
                                    format!("inout<{}>", p.ty.abi_fingerprint())
                                } else {
                                    p.ty.abi_fingerprint()
                                }
                            })
                            .collect();
                        mangle_fn_symbol(
                            &module.name,
                            &func.name,
                            module.abi_version,
                            &param_fps,
                            &func.ret_ty,
                        )
                    }
                }
            };
            local_fn_symbols.insert(func.name.clone(), sym);
            local_fn_inout_params.insert(
                func.name.clone(),
                func.params.iter().map(|p| p.is_inout).collect(),
            );
        }

        let mut extern_fn_symbols = HashMap::new();
        for ext_fn in &module.extern_functions {
            let param_fps: Vec<String> =
                ext_fn.params.iter().map(MirType::abi_fingerprint).collect();
            let sym = mangle_fn_symbol(
                &ext_fn.module,
                &ext_fn.name,
                ext_fn.abi_version,
                &param_fps,
                &ext_fn.ret_ty,
            );
            extern_fn_symbols.insert((ext_fn.module.clone(), ext_fn.name.clone()), sym);
        }

        let mut extern_c_fn_inout_params = HashMap::new();
        for ext_c in &module.extern_fns {
            extern_c_fn_inout_params.insert(
                ext_c.name.clone(),
                ext_c.params.iter().map(|p| p.is_inout).collect(),
            );
        }

        Self {
            module,
            text: String::with_capacity(4096),
            rodata: String::with_capacity(512),
            exported_symbols: Vec::new(),
            local_fn_symbols,
            local_fn_inout_params,
            extern_fn_symbols,
            extern_c_fn_inout_params,
            rodata_strings: HashMap::new(),
            str_counter: 0,
            label_counter: 0,
            dwarf_line: 1,
            needs_bool_strings: false,
            needs_trap_helper: false,
        }
    }

    fn next_label(&mut self, prefix: &str) -> String {
        let id = self.label_counter;
        self.label_counter += 1;
        format!(".L{prefix}_{id}")
    }

    fn next_loc(&mut self) {
        let line = self.dwarf_line;
        self.dwarf_line += 1;
        writeln!(self.text, "    .loc 1 {line} 0").unwrap();
    }

    fn intern_rodata_cstr(&mut self, content: &str) -> String {
        if let Some(existing) = self.rodata_strings.get(content) {
            return existing.clone();
        }
        let id = self.str_counter;
        self.str_counter += 1;
        let label = format!(".Lstr_{id}");
        writeln!(self.rodata, "{label}:").unwrap();
        writeln!(self.rodata, "    .asciz \"{}\"", escape_asm_str(content)).unwrap();
        self.rodata_strings
            .insert(content.to_string(), label.clone());
        label
    }

    fn emit_all(&mut self) -> Result<EmittedUnit, X86Error> {
        for func in &self.module.functions {
            self.emit_function(func)?;
        }

        if self.needs_trap_helper {
            self.emit_trap_helper();
        }

        let mut out = String::with_capacity(self.text.len() + self.rodata.len() + 512);
        let source_file = format!("{}.fmx", sanitize_ident(&self.module.name));
        writeln!(out, "    .intel_syntax noprefix").unwrap();
        writeln!(out, "    .file 1 \"{source_file}\"").unwrap();
        writeln!(out).unwrap();

        if self.needs_bool_strings || !self.rodata.is_empty() {
            writeln!(out, "    .section .rodata").unwrap();
            if self.needs_bool_strings {
                writeln!(out, ".Lfermix_true:").unwrap();
                writeln!(out, "    .asciz \"true\"").unwrap();
                writeln!(out, ".Lfermix_false:").unwrap();
                writeln!(out, "    .asciz \"false\"").unwrap();
            }
            if !self.rodata.is_empty() {
                out.push_str(&self.rodata);
            }
            writeln!(out).unwrap();
        }

        writeln!(out, "    .text").unwrap();
        out.push_str(&self.text);
        writeln!(out).unwrap();
        writeln!(out, "    .section .note.GNU-stack,\"\",@progbits").unwrap();

        Ok(EmittedUnit {
            module_name: self.module.name.clone(),
            source_code: out,
            exported_symbols: self.exported_symbols.clone(),
        })
    }

    fn emit_trap_helper(&mut self) {
        let fmt_lbl = self.intern_rodata_cstr("fermix trap: %s\n");
        writeln!(self.text, ".Lfermix_trap:").unwrap();
        writeln!(self.text, "    push rbp").unwrap();
        writeln!(self.text, "    mov rbp, rsp").unwrap();
        writeln!(self.text, "    mov rsi, rdi").unwrap();
        writeln!(self.text, "    lea rdi, [rip + {fmt_lbl}]").unwrap();
        writeln!(self.text, "    xor eax, eax").unwrap();
        writeln!(self.text, "    call printf").unwrap();
        writeln!(self.text, "    call abort").unwrap();
        writeln!(self.text).unwrap();
    }

    fn emit_function(&mut self, func: &MirFunction) -> Result<(), X86Error> {
        let sym = self.local_fn_symbols[&func.name].clone();
        let is_global = func.linkage == Linkage::EntryMain
            || func.linkage == Linkage::Exported
            || func.export_c;

        if func.linkage == Linkage::Exported || func.export_c {
            self.exported_symbols.push(sym.clone());
        }

        // Compute stack frame layout for params, locals, and implicit ForRange loop vars/bounds.
        let (slots, for_end_slots, frame_size) = layout_function_frame(func)?;

        if is_global {
            writeln!(self.text, "    .globl {sym}").unwrap();
        }
        writeln!(self.text, "    .type {sym}, @function").unwrap();
        writeln!(self.text, "{sym}:").unwrap();
        self.next_loc();

        // Standard System V ABI prologue (16-byte aligned stack).
        writeln!(self.text, "    push rbp").unwrap();
        writeln!(self.text, "    mov rbp, rsp").unwrap();
        if frame_size > 0 {
            writeln!(self.text, "    sub rsp, {frame_size}").unwrap();
        }

        // Spill incoming parameters into their stack slots.
        for (idx, param) in func.params.iter().enumerate() {
            let slot = &slots[&param.name];
            if idx < SYSV_INT_ARG_REGS.len() {
                let reg = SYSV_INT_ARG_REGS[idx];
                writeln!(
                    self.text,
                    "    mov qword ptr [rbp - {}], {reg}",
                    slot.offset
                )
                .unwrap();
            } else {
                // 7th+ argument sits above saved rbp (rbp+0) and return address (rbp+8).
                let caller_off = 16 + (idx - SYSV_INT_ARG_REGS.len()) * 8;
                writeln!(self.text, "    mov rax, qword ptr [rbp + {caller_off}]").unwrap();
                writeln!(self.text, "    mov qword ptr [rbp - {}], rax", slot.offset).unwrap();
            }
        }

        // Zero-initialize non-uninit local slots.
        for local in &func.locals {
            let slot = &slots[&local.name];
            if slot.zero_init {
                let qwords = slot.byte_size.div_ceil(8);
                for q in 0..qwords {
                    let off = slot.offset - q * 8;
                    writeln!(self.text, "    mov qword ptr [rbp - {off}], 0").unwrap();
                }
            }
        }

        let mut for_idx = 0usize;
        for bb in &func.blocks {
            let bb_label = bb_asm_label(&sym, &bb.label);
            writeln!(self.text, "{bb_label}:").unwrap();
            for stmt in &bb.statements {
                self.emit_statement(stmt, &slots, &for_end_slots, &mut for_idx)?;
            }
            self.emit_terminator(&bb.terminator, func, &sym, &slots)?;
        }

        writeln!(self.text, "    .size {sym}, .-{sym}").unwrap();
        writeln!(self.text).unwrap();
        Ok(())
    }

    fn emit_statement(
        &mut self,
        stmt: &Statement,
        slots: &HashMap<String, SlotInfo>,
        for_end_slots: &[usize],
        for_idx: &mut usize,
    ) -> Result<(), X86Error> {
        match stmt {
            Statement::Assign { dst, rvalue } => {
                self.next_loc();
                let dst_slot = slots.get(dst).ok_or_else(|| {
                    X86Error::Codegen(format!("unknown destination local `{dst}`"))
                })?;
                self.emit_rvalue_into_rax(rvalue, slots)?;
                self.store_rax_to_slot(dst_slot)?;
            }
            Statement::ArraySet {
                dst_array,
                index,
                value,
            } => {
                self.next_loc();
                let arr_slot = slots.get(dst_array).ok_or_else(|| {
                    X86Error::Codegen(format!("unknown array local `{dst_array}`"))
                })?;
                let elem_ty = match &arr_slot.ty {
                    MirType::Array { elem, .. } => elem.as_ref(),
                    other => {
                        return Err(X86Error::Codegen(format!(
                            "ArraySet on non-array `{dst_array}` of type {other:?}"
                        )));
                    }
                };
                let elem_size = scalar_size(elem_ty)?;
                // Evaluate value -> r11, index -> rcx, base -> r10
                self.load_operand_into_reg(value, "rax", slots)?;
                writeln!(self.text, "    mov r11, rax").unwrap();
                self.load_operand_into_reg(index, "rcx", slots)?;
                if arr_slot.is_inout {
                    writeln!(
                        self.text,
                        "    mov r10, qword ptr [rbp - {}]",
                        arr_slot.offset
                    )
                    .unwrap();
                } else {
                    // Array starts at lowest address of its stack region: rbp - offset
                    writeln!(self.text, "    lea r10, [rbp - {}]", arr_slot.offset).unwrap();
                }
                if elem_size != 1 {
                    writeln!(self.text, "    imul rcx, rcx, {elem_size}").unwrap();
                }
                writeln!(self.text, "    add r10, rcx").unwrap();
                self.store_reg_to_mem("r11", "[r10]", elem_ty)?;
            }
            Statement::ForRange {
                var,
                start,
                end,
                body,
            } => {
                self.next_loc();
                let end_slot_off = for_end_slots[*for_idx];
                *for_idx += 1;

                let var_slot = slots.get(var).ok_or_else(|| {
                    X86Error::Codegen(format!("missing stack slot for ForRange var `{var}`"))
                })?;

                // Evaluate start -> var_slot; end -> end_slot_off (evaluated once before loop).
                self.load_operand_into_reg(start, "rax", slots)?;
                self.store_rax_to_slot(var_slot)?;
                self.load_operand_into_reg(end, "rax", slots)?;
                writeln!(self.text, "    mov qword ptr [rbp - {end_slot_off}], rax").unwrap();

                let head_lbl = self.next_label("for_head");
                let exit_lbl = self.next_label("for_exit");

                writeln!(self.text, "{head_lbl}:").unwrap();
                self.load_slot_into_reg(var_slot, "rax")?;
                writeln!(self.text, "    mov rcx, qword ptr [rbp - {end_slot_off}]").unwrap();
                writeln!(self.text, "    cmp rax, rcx").unwrap();
                let jcc_exit = if is_unsigned_type(&var_slot.ty) {
                    "jae"
                } else {
                    "jge"
                };
                writeln!(self.text, "    {jcc_exit} {exit_lbl}").unwrap();

                for inner in body {
                    self.emit_statement(inner, slots, for_end_slots, for_idx)?;
                }

                // Increment loop induction variable and jump back to loop head.
                self.load_slot_into_reg(var_slot, "rax")?;
                writeln!(self.text, "    add rax, 1").unwrap();
                self.store_rax_to_slot(var_slot)?;
                writeln!(self.text, "    jmp {head_lbl}").unwrap();
                writeln!(self.text, "{exit_lbl}:").unwrap();
            }
            Statement::AssumeSliceMinLen { .. } | Statement::AssumeSliceIdxLt { .. } => {}
            Statement::WhereTrap { condition, message } => {
                self.next_loc();
                self.needs_trap_helper = true;
                let ok_lbl = self.next_label("where_ok");
                let msg_lbl = self.intern_rodata_cstr(message);
                self.load_operand_into_reg(condition, "rax", slots)?;
                writeln!(self.text, "    test rax, rax").unwrap();
                writeln!(self.text, "    jne {ok_lbl}").unwrap();
                writeln!(self.text, "    lea rdi, [rip + {msg_lbl}]").unwrap();
                writeln!(self.text, "    call .Lfermix_trap").unwrap();
                writeln!(self.text, "{ok_lbl}:").unwrap();
            }
            Statement::CallVoid { target, args } => {
                self.next_loc();
                self.emit_call(target, args, slots)?;
            }
            Statement::PrintLine { label, value, ty } => {
                self.next_loc();
                self.emit_print_line(label, value, ty, slots)?;
            }
            other => {
                return Err(X86Error::Codegen(format!(
                    "unsupported MIR statement in x86_64 backend: {other:?}"
                )));
            }
        }
        Ok(())
    }

    fn emit_rvalue_into_rax(
        &mut self,
        rvalue: &Rvalue,
        slots: &HashMap<String, SlotInfo>,
    ) -> Result<(), X86Error> {
        match rvalue {
            Rvalue::Use(op) => {
                self.load_operand_into_reg(op, "rax", slots)?;
            }
            Rvalue::Binary { op, lhs, rhs } => {
                let unsigned =
                    infer_operand_is_unsigned(lhs, slots) || infer_operand_is_unsigned(rhs, slots);
                self.load_operand_into_reg(lhs, "rax", slots)?;
                self.load_operand_into_reg(rhs, "rcx", slots)?;
                match op {
                    BinOp::Add => writeln!(self.text, "    add rax, rcx").unwrap(),
                    BinOp::Sub => writeln!(self.text, "    sub rax, rcx").unwrap(),
                    BinOp::Mul => writeln!(self.text, "    imul rax, rcx").unwrap(),
                    BinOp::Div => {
                        if unsigned {
                            writeln!(self.text, "    xor edx, edx").unwrap();
                            writeln!(self.text, "    div rcx").unwrap();
                        } else {
                            writeln!(self.text, "    cqo").unwrap();
                            writeln!(self.text, "    idiv rcx").unwrap();
                        }
                    }
                    BinOp::Rem => {
                        if unsigned {
                            writeln!(self.text, "    xor edx, edx").unwrap();
                            writeln!(self.text, "    div rcx").unwrap();
                        } else {
                            writeln!(self.text, "    cqo").unwrap();
                            writeln!(self.text, "    idiv rcx").unwrap();
                        }
                        writeln!(self.text, "    mov rax, rdx").unwrap();
                    }
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        let setcc = match (op, unsigned) {
                            (BinOp::Eq, _) => "sete",
                            (BinOp::Ne, _) => "setne",
                            (BinOp::Lt, false) => "setl",
                            (BinOp::Lt, true) => "setb",
                            (BinOp::Le, false) => "setle",
                            (BinOp::Le, true) => "setbe",
                            (BinOp::Gt, false) => "setg",
                            (BinOp::Gt, true) => "seta",
                            (BinOp::Ge, false) => "setge",
                            (BinOp::Ge, true) => "setae",
                            _ => unreachable!(),
                        };
                        writeln!(self.text, "    cmp rax, rcx").unwrap();
                        writeln!(self.text, "    {setcc} al").unwrap();
                        writeln!(self.text, "    movzx rax, al").unwrap();
                    }
                    BinOp::And => {
                        writeln!(self.text, "    test rax, rax").unwrap();
                        writeln!(self.text, "    setne al").unwrap();
                        writeln!(self.text, "    test rcx, rcx").unwrap();
                        writeln!(self.text, "    setne cl").unwrap();
                        writeln!(self.text, "    and al, cl").unwrap();
                        writeln!(self.text, "    movzx rax, al").unwrap();
                    }
                    BinOp::Or => {
                        writeln!(self.text, "    or rax, rcx").unwrap();
                        writeln!(self.text, "    setne al").unwrap();
                        writeln!(self.text, "    movzx rax, al").unwrap();
                    }
                    BinOp::BitAnd => writeln!(self.text, "    and rax, rcx").unwrap(),
                    BinOp::BitOr => writeln!(self.text, "    or rax, rcx").unwrap(),
                    BinOp::BitXor => writeln!(self.text, "    xor rax, rcx").unwrap(),
                    BinOp::Shl => writeln!(self.text, "    shl rax, cl").unwrap(),
                    BinOp::Shr => {
                        if unsigned {
                            writeln!(self.text, "    shr rax, cl").unwrap();
                        } else {
                            writeln!(self.text, "    sar rax, cl").unwrap();
                        }
                    }
                }
            }
            Rvalue::Unary { op, operand } => {
                self.load_operand_into_reg(operand, "rax", slots)?;
                match op {
                    UnaryOp::Neg => {
                        writeln!(self.text, "    neg rax").unwrap();
                    }
                    UnaryOp::Not => {
                        writeln!(self.text, "    test rax, rax").unwrap();
                        writeln!(self.text, "    sete al").unwrap();
                        writeln!(self.text, "    movzx rax, al").unwrap();
                    }
                }
            }
            Rvalue::ArrayGet { array, index } => {
                let arr_name = match array {
                    Operand::Local(n) => n,
                    Operand::Const(_) => {
                        return Err(X86Error::Codegen(
                            "ArrayGet expects a local array operand".to_string(),
                        ));
                    }
                };
                let arr_slot = slots.get(arr_name).ok_or_else(|| {
                    X86Error::Codegen(format!("unknown array local `{arr_name}`"))
                })?;
                let elem_ty = match &arr_slot.ty {
                    MirType::Array { elem, .. } => elem.as_ref(),
                    other => {
                        return Err(X86Error::Codegen(format!(
                            "ArrayGet on non-array `{arr_name}` of type {other:?}"
                        )));
                    }
                };
                let elem_size = scalar_size(elem_ty)?;
                self.load_operand_into_reg(index, "rcx", slots)?;
                if arr_slot.is_inout {
                    writeln!(
                        self.text,
                        "    mov r10, qword ptr [rbp - {}]",
                        arr_slot.offset
                    )
                    .unwrap();
                } else {
                    writeln!(self.text, "    lea r10, [rbp - {}]", arr_slot.offset).unwrap();
                }
                if elem_size != 1 {
                    writeln!(self.text, "    imul rcx, rcx, {elem_size}").unwrap();
                }
                writeln!(self.text, "    add r10, rcx").unwrap();
                self.load_mem_into_reg("[r10]", "rax", elem_ty)?;
            }
            Rvalue::Call { target, args } => {
                self.emit_call(target, args, slots)?;
            }
            other => {
                return Err(X86Error::Codegen(format!(
                    "unsupported MIR rvalue in x86_64 backend: {other:?}"
                )));
            }
        }
        Ok(())
    }

    fn emit_call(
        &mut self,
        target: &CallTarget,
        args: &[Operand],
        slots: &HashMap<String, SlotInfo>,
    ) -> Result<(), X86Error> {
        let callee_sym = self.resolve_call_target(target)?;
        let callee_inout: Option<Vec<bool>> = match target {
            CallTarget::Local(name) => self.local_fn_inout_params.get(name).cloned(),
            CallTarget::Extern { .. } => None,
            CallTarget::ExternC(name) => self.extern_c_fn_inout_params.get(name).cloned(),
        };

        // Stack arguments (> 6 args) must be pushed in reverse order while keeping
        // 16-byte stack alignment before `call`.
        let stack_arg_count = args.len().saturating_sub(SYSV_INT_ARG_REGS.len());
        let needs_align_pad = stack_arg_count % 2 == 1;
        if needs_align_pad {
            writeln!(self.text, "    sub rsp, 8").unwrap();
        }

        for idx in (SYSV_INT_ARG_REGS.len()..args.len()).rev() {
            let expects_inout = callee_inout
                .as_deref()
                .and_then(|f| f.get(idx).copied())
                .unwrap_or(false);
            self.load_call_arg(&args[idx], expects_inout, "rax", slots, target, idx)?;
            writeln!(self.text, "    push rax").unwrap();
        }

        // First 6 arguments in rdi, rsi, rdx, rcx, r8, r9.
        let reg_count = args.len().min(SYSV_INT_ARG_REGS.len());
        for (idx, &reg) in SYSV_INT_ARG_REGS.iter().enumerate().take(reg_count) {
            let expects_inout = callee_inout
                .as_deref()
                .and_then(|f| f.get(idx).copied())
                .unwrap_or(false);
            self.load_call_arg(&args[idx], expects_inout, reg, slots, target, idx)?;
        }

        // For ExternC (potentially variadic C functions), clear al = 0 vector regs.
        if matches!(target, CallTarget::ExternC(_)) {
            writeln!(self.text, "    xor eax, eax").unwrap();
        }

        writeln!(self.text, "    call {callee_sym}").unwrap();

        let stack_cleanup = (stack_arg_count + usize::from(needs_align_pad)) * 8;
        if stack_cleanup > 0 {
            writeln!(self.text, "    add rsp, {stack_cleanup}").unwrap();
        }

        Ok(())
    }

    fn load_call_arg(
        &mut self,
        arg: &Operand,
        expects_inout: bool,
        dest_reg: &str,
        slots: &HashMap<String, SlotInfo>,
        target: &CallTarget,
        idx: usize,
    ) -> Result<(), X86Error> {
        if expects_inout {
            match arg {
                Operand::Local(name) => {
                    let slot = slots.get(name).ok_or_else(|| {
                        X86Error::Codegen(format!("unknown inout argument local `{name}`"))
                    })?;
                    if slot.is_inout {
                        // Forward existing pointer directly.
                        writeln!(
                            self.text,
                            "    mov {dest_reg}, qword ptr [rbp - {}]",
                            slot.offset
                        )
                        .unwrap();
                    } else {
                        // Take address of stack slot (&local).
                        writeln!(self.text, "    lea {dest_reg}, [rbp - {}]", slot.offset).unwrap();
                    }
                    Ok(())
                }
                Operand::Const(_) => Err(X86Error::Codegen(format!(
                    "cannot pass constant literal to inout parameter #{idx} of {target:?}"
                ))),
            }
        } else {
            self.load_operand_into_reg(arg, dest_reg, slots)
        }
    }

    fn emit_print_line(
        &mut self,
        label: &str,
        value: &Operand,
        ty: &MirType,
        slots: &HashMap<String, SlotInfo>,
    ) -> Result<(), X86Error> {
        match ty {
            MirType::I64 | MirType::Isize => {
                let fmt_lbl = self.intern_rodata_cstr(&format!("{label}=%ld\n"));
                self.load_operand_into_reg(value, "rsi", slots)?;
                writeln!(self.text, "    lea rdi, [rip + {fmt_lbl}]").unwrap();
                writeln!(self.text, "    xor eax, eax").unwrap();
                writeln!(self.text, "    call printf").unwrap();
            }
            MirType::U64 | MirType::Usize => {
                let fmt_lbl = self.intern_rodata_cstr(&format!("{label}=%lu\n"));
                self.load_operand_into_reg(value, "rsi", slots)?;
                writeln!(self.text, "    lea rdi, [rip + {fmt_lbl}]").unwrap();
                writeln!(self.text, "    xor eax, eax").unwrap();
                writeln!(self.text, "    call printf").unwrap();
            }
            MirType::I32 | MirType::I16 | MirType::I8 => {
                let fmt_lbl = self.intern_rodata_cstr(&format!("{label}=%d\n"));
                self.load_operand_into_reg(value, "rsi", slots)?;
                writeln!(self.text, "    lea rdi, [rip + {fmt_lbl}]").unwrap();
                writeln!(self.text, "    xor eax, eax").unwrap();
                writeln!(self.text, "    call printf").unwrap();
            }
            MirType::U32 | MirType::U16 | MirType::U8 => {
                let fmt_lbl = self.intern_rodata_cstr(&format!("{label}=%u\n"));
                self.load_operand_into_reg(value, "rsi", slots)?;
                writeln!(self.text, "    lea rdi, [rip + {fmt_lbl}]").unwrap();
                writeln!(self.text, "    xor eax, eax").unwrap();
                writeln!(self.text, "    call printf").unwrap();
            }
            MirType::Bool => {
                self.needs_bool_strings = true;
                let fmt_lbl = self.intern_rodata_cstr(&format!("{label}=%s\n"));
                self.load_operand_into_reg(value, "rax", slots)?;
                // Branchless cmovne select between "true" and "false".
                writeln!(self.text, "    lea rdx, [rip + .Lfermix_true]").unwrap();
                writeln!(self.text, "    lea rsi, [rip + .Lfermix_false]").unwrap();
                writeln!(self.text, "    test rax, rax").unwrap();
                writeln!(self.text, "    cmovne rsi, rdx").unwrap();
                writeln!(self.text, "    lea rdi, [rip + {fmt_lbl}]").unwrap();
                writeln!(self.text, "    xor eax, eax").unwrap();
                writeln!(self.text, "    call printf").unwrap();
            }
            other => {
                return Err(X86Error::Codegen(format!(
                    "unsupported PrintLine type in x86_64 backend: {other:?}"
                )));
            }
        }
        Ok(())
    }

    fn emit_terminator(
        &mut self,
        term: &Terminator,
        func: &MirFunction,
        fn_sym: &str,
        slots: &HashMap<String, SlotInfo>,
    ) -> Result<(), X86Error> {
        self.next_loc();
        match term {
            Terminator::Goto(target) => {
                writeln!(self.text, "    jmp {}", bb_asm_label(fn_sym, target)).unwrap();
            }
            Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => {
                self.load_operand_into_reg(cond, "rax", slots)?;
                writeln!(self.text, "    test rax, rax").unwrap();
                writeln!(self.text, "    jne {}", bb_asm_label(fn_sym, then_bb)).unwrap();
                writeln!(self.text, "    jmp {}", bb_asm_label(fn_sym, else_bb)).unwrap();
            }
            Terminator::SwitchTag {
                scrutinee,
                cases,
                default_bb,
            } => {
                self.load_operand_into_reg(scrutinee, "rax", slots)?;
                for (tag, target_bb) in cases {
                    writeln!(self.text, "    cmp eax, {tag}").unwrap();
                    writeln!(self.text, "    je {}", bb_asm_label(fn_sym, target_bb)).unwrap();
                }
                writeln!(self.text, "    jmp {}", bb_asm_label(fn_sym, default_bb)).unwrap();
            }
            Terminator::SwitchInt {
                scrutinee,
                cases,
                default_bb,
            } => {
                self.load_operand_into_reg(scrutinee, "rax", slots)?;
                for (val, target_bb) in cases {
                    writeln!(self.text, "    mov rcx, {val}").unwrap();
                    writeln!(self.text, "    cmp rax, rcx").unwrap();
                    writeln!(self.text, "    je {}", bb_asm_label(fn_sym, target_bb)).unwrap();
                }
                writeln!(self.text, "    jmp {}", bb_asm_label(fn_sym, default_bb)).unwrap();
            }
            Terminator::Return(Some(op)) => {
                self.load_operand_into_reg(op, "rax", slots)?;
                writeln!(self.text, "    mov rsp, rbp").unwrap();
                writeln!(self.text, "    pop rbp").unwrap();
                writeln!(self.text, "    ret").unwrap();
            }
            Terminator::Return(None) => {
                if func.linkage == Linkage::EntryMain {
                    writeln!(self.text, "    xor eax, eax").unwrap();
                }
                writeln!(self.text, "    mov rsp, rbp").unwrap();
                writeln!(self.text, "    pop rbp").unwrap();
                writeln!(self.text, "    ret").unwrap();
            }
            Terminator::Trap(msg) => {
                self.needs_trap_helper = true;
                let msg_lbl = self.intern_rodata_cstr(msg);
                writeln!(self.text, "    lea rdi, [rip + {msg_lbl}]").unwrap();
                writeln!(self.text, "    call .Lfermix_trap").unwrap();
            }
        }
        Ok(())
    }

    fn resolve_call_target(&self, target: &CallTarget) -> Result<String, X86Error> {
        match target {
            CallTarget::Local(name) => self
                .local_fn_symbols
                .get(name)
                .cloned()
                .ok_or_else(|| X86Error::Codegen(format!("unknown local function `{name}`"))),
            CallTarget::Extern { module, name } => self
                .extern_fn_symbols
                .get(&(module.clone(), name.clone()))
                .cloned()
                .ok_or_else(|| {
                    X86Error::Codegen(format!("unknown extern function `{module}::{name}`"))
                }),
            CallTarget::ExternC(name) => Ok(sanitize_ident(name)),
        }
    }

    fn load_operand_into_reg(
        &mut self,
        op: &Operand,
        reg: &str,
        slots: &HashMap<String, SlotInfo>,
    ) -> Result<(), X86Error> {
        match op {
            Operand::Local(name) => {
                let slot = slots
                    .get(name)
                    .ok_or_else(|| X86Error::Codegen(format!("unknown local `{name}`")))?;
                self.load_slot_into_reg(slot, reg)
            }
            Operand::Const(c) => {
                let imm = const_to_i64(c)?;
                if imm == 0 {
                    let r32 = reg64_to_reg32(reg);
                    writeln!(self.text, "    xor {r32}, {r32}").unwrap();
                } else if i32::try_from(imm).is_ok() {
                    writeln!(self.text, "    mov {reg}, {imm}").unwrap();
                } else {
                    writeln!(self.text, "    movabs {reg}, {imm}").unwrap();
                }
                Ok(())
            }
        }
    }

    fn load_slot_into_reg(&mut self, slot: &SlotInfo, reg: &str) -> Result<(), X86Error> {
        if slot.is_inout {
            writeln!(self.text, "    mov r10, qword ptr [rbp - {}]", slot.offset).unwrap();
            self.load_mem_into_reg("[r10]", reg, &slot.ty)
        } else {
            let mem = format!("[rbp - {}]", slot.offset);
            self.load_mem_into_reg(&mem, reg, &slot.ty)
        }
    }

    fn store_rax_to_slot(&mut self, slot: &SlotInfo) -> Result<(), X86Error> {
        if slot.is_inout {
            writeln!(self.text, "    mov r10, qword ptr [rbp - {}]", slot.offset).unwrap();
            self.store_reg_to_mem("rax", "[r10]", &slot.ty)
        } else {
            let mem = format!("[rbp - {}]", slot.offset);
            self.store_reg_to_mem("rax", &mem, &slot.ty)
        }
    }

    fn load_mem_into_reg(&mut self, mem: &str, reg: &str, ty: &MirType) -> Result<(), X86Error> {
        match ty {
            MirType::Bool | MirType::U8 => {
                writeln!(self.text, "    movzx {reg}, byte ptr {mem}").unwrap();
            }
            MirType::I8 => {
                writeln!(self.text, "    movsx {reg}, byte ptr {mem}").unwrap();
            }
            MirType::U16 => {
                writeln!(self.text, "    movzx {reg}, word ptr {mem}").unwrap();
            }
            MirType::I16 => {
                writeln!(self.text, "    movsx {reg}, word ptr {mem}").unwrap();
            }
            MirType::U32 => {
                let r32 = reg64_to_reg32(reg);
                writeln!(self.text, "    mov {r32}, dword ptr {mem}").unwrap();
            }
            MirType::I32 => {
                writeln!(self.text, "    movsxd {reg}, dword ptr {mem}").unwrap();
            }
            MirType::I64
            | MirType::U64
            | MirType::Isize
            | MirType::Usize
            | MirType::Ptr
            | MirType::ResilientHandle(_)
            | MirType::Unit => {
                writeln!(self.text, "    mov {reg}, qword ptr {mem}").unwrap();
            }
            other => {
                return Err(X86Error::Codegen(format!(
                    "unsupported scalar load type in x86_64 backend: {other:?}"
                )));
            }
        }
        Ok(())
    }

    fn store_reg_to_mem(&mut self, reg: &str, mem: &str, ty: &MirType) -> Result<(), X86Error> {
        match ty {
            MirType::Bool | MirType::U8 | MirType::I8 => {
                let r8 = reg64_to_reg8(reg);
                writeln!(self.text, "    mov byte ptr {mem}, {r8}").unwrap();
            }
            MirType::U16 | MirType::I16 => {
                let r16 = reg64_to_reg16(reg);
                writeln!(self.text, "    mov word ptr {mem}, {r16}").unwrap();
            }
            MirType::U32 | MirType::I32 => {
                let r32 = reg64_to_reg32(reg);
                writeln!(self.text, "    mov dword ptr {mem}, {r32}").unwrap();
            }
            MirType::I64
            | MirType::U64
            | MirType::Isize
            | MirType::Usize
            | MirType::Ptr
            | MirType::ResilientHandle(_)
            | MirType::Unit => {
                writeln!(self.text, "    mov qword ptr {mem}, {reg}").unwrap();
            }
            other => {
                return Err(X86Error::Codegen(format!(
                    "unsupported scalar store type in x86_64 backend: {other:?}"
                )));
            }
        }
        Ok(())
    }
}

type FrameLayout = (HashMap<String, SlotInfo>, Vec<usize>, usize);

/// Allocates stack slots for all parameters, locals, and implicit `ForRange`
/// loop induction variables and end-bound temporaries, returning a 16-byte
/// aligned total frame size.
fn layout_function_frame(func: &MirFunction) -> Result<FrameLayout, X86Error> {
    let mut slots: HashMap<String, SlotInfo> = HashMap::new();
    let mut offset = 0usize;

    for p in &func.params {
        offset += 8;
        slots.insert(
            p.name.clone(),
            SlotInfo {
                offset,
                ty: p.ty.clone(),
                is_inout: p.is_inout,
                zero_init: false,
                byte_size: 8,
            },
        );
    }

    for l in &func.locals {
        let byte_size = slot_byte_size(&l.ty)?;
        let aligned = align_up(byte_size, 8);
        offset += aligned;
        slots.insert(
            l.name.clone(),
            SlotInfo {
                offset,
                ty: l.ty.clone(),
                is_inout: false,
                zero_init: !l.uninit,
                byte_size: aligned,
            },
        );
    }

    // Pre-scan all ForRange loops (including nested loops) to reserve end-bound
    // temporaries and any undeclared loop counter variables.
    let mut for_end_slots = Vec::new();
    let mut seen_vars: HashSet<String> = slots.keys().cloned().collect();
    for bb in &func.blocks {
        collect_for_range_slots(
            &bb.statements,
            &mut slots,
            &mut seen_vars,
            &mut for_end_slots,
            &mut offset,
        );
    }

    // Round up to a multiple of 16 bytes for System V ABI stack alignment.
    let frame_size = align_up(offset, 16);
    Ok((slots, for_end_slots, frame_size))
}

fn collect_for_range_slots(
    stmts: &[Statement],
    slots: &mut HashMap<String, SlotInfo>,
    seen_vars: &mut HashSet<String>,
    for_end_slots: &mut Vec<usize>,
    offset: &mut usize,
) {
    for stmt in stmts {
        if let Statement::ForRange {
            var,
            start,
            end,
            body,
        } = stmt
        {
            if !seen_vars.contains(var) {
                let ty = infer_operand_type_from_slots(start, slots)
                    .or_else(|| infer_operand_type_from_slots(end, slots))
                    .unwrap_or(MirType::I64);
                *offset += 8;
                slots.insert(
                    var.clone(),
                    SlotInfo {
                        offset: *offset,
                        ty,
                        is_inout: false,
                        zero_init: false,
                        byte_size: 8,
                    },
                );
                seen_vars.insert(var.clone());
            }
            *offset += 8;
            for_end_slots.push(*offset);
            collect_for_range_slots(body, slots, seen_vars, for_end_slots, offset);
        }
    }
}

fn infer_operand_type_from_slots(
    op: &Operand,
    slots: &HashMap<String, SlotInfo>,
) -> Option<MirType> {
    match op {
        Operand::Local(name) => slots.get(name).map(|s| s.ty.clone()),
        Operand::Const(c) => Some(match c {
            ConstValue::Bool(_) => MirType::Bool,
            ConstValue::I8(_) => MirType::I8,
            ConstValue::U8(_) => MirType::U8,
            ConstValue::I16(_) => MirType::I16,
            ConstValue::U16(_) => MirType::U16,
            ConstValue::I32(_) => MirType::I32,
            ConstValue::U32(_) => MirType::U32,
            ConstValue::I64(_) => MirType::I64,
            ConstValue::U64(_) => MirType::U64,
            ConstValue::Usize(_) => MirType::Usize,
            ConstValue::F32(_) => MirType::F32,
            ConstValue::F64(_) => MirType::F64,
            ConstValue::Str(_) => MirType::Str,
        }),
    }
}

fn infer_operand_is_unsigned(op: &Operand, slots: &HashMap<String, SlotInfo>) -> bool {
    infer_operand_type_from_slots(op, slots)
        .as_ref()
        .is_some_and(is_unsigned_type)
}

fn is_unsigned_type(ty: &MirType) -> bool {
    matches!(
        ty,
        MirType::Bool | MirType::U8 | MirType::U16 | MirType::U32 | MirType::U64 | MirType::Usize
    )
}

fn scalar_size(ty: &MirType) -> Result<usize, X86Error> {
    match ty {
        MirType::Bool | MirType::I8 | MirType::U8 => Ok(1),
        MirType::I16 | MirType::U16 => Ok(2),
        MirType::I32 | MirType::U32 => Ok(4),
        MirType::I64
        | MirType::U64
        | MirType::Isize
        | MirType::Usize
        | MirType::Ptr
        | MirType::ResilientHandle(_)
        | MirType::Unit => Ok(8),
        other => Err(X86Error::Codegen(format!(
            "unsupported scalar size for type {other:?}"
        ))),
    }
}

fn slot_byte_size(ty: &MirType) -> Result<usize, X86Error> {
    match ty {
        MirType::Array { elem, len } => Ok(scalar_size(elem)? * (*len).max(1)),
        _ => Ok(8),
    }
}

fn align_up(val: usize, align: usize) -> usize {
    if align == 0 {
        return val;
    }
    val.div_ceil(align) * align
}

fn const_to_i64(c: &ConstValue) -> Result<i64, X86Error> {
    match c {
        ConstValue::Bool(b) => Ok(i64::from(*b)),
        ConstValue::I8(v) => Ok(i64::from(*v)),
        ConstValue::U8(v) => Ok(i64::from(*v)),
        ConstValue::I16(v) => Ok(i64::from(*v)),
        ConstValue::U16(v) => Ok(i64::from(*v)),
        ConstValue::I32(v) => Ok(i64::from(*v)),
        ConstValue::U32(v) => Ok(i64::from(*v)),
        ConstValue::I64(v) => Ok(*v),
        ConstValue::U64(v) => Ok(i64::from_ne_bytes(v.to_ne_bytes())),
        ConstValue::Usize(v) => Ok(i64::from_ne_bytes((*v as u64).to_ne_bytes())),
        ConstValue::F32(_) | ConstValue::F64(_) | ConstValue::Str(_) => Err(X86Error::Codegen(
            "floating-point and string constants are not yet supported in integer register lowering"
                .to_string(),
        )),
    }
}

fn reg64_to_reg32(reg: &str) -> &'static str {
    match reg {
        "rax" => "eax",
        "rcx" => "ecx",
        "rdx" => "edx",
        "rbx" => "ebx",
        "rsi" => "esi",
        "rdi" => "edi",
        "r8" => "r8d",
        "r9" => "r9d",
        "r10" => "r10d",
        "r11" => "r11d",
        _ => "eax",
    }
}

fn reg64_to_reg16(reg: &str) -> &'static str {
    match reg {
        "rax" => "ax",
        "rcx" => "cx",
        "rdx" => "dx",
        "rbx" => "bx",
        "rsi" => "si",
        "rdi" => "di",
        "r8" => "r8w",
        "r9" => "r9w",
        "r10" => "r10w",
        "r11" => "r11w",
        _ => "ax",
    }
}

fn reg64_to_reg8(reg: &str) -> &'static str {
    match reg {
        "rax" => "al",
        "rcx" => "cl",
        "rdx" => "dl",
        "rbx" => "bl",
        "rsi" => "sil",
        "rdi" => "dil",
        "r8" => "r8b",
        "r9" => "r9b",
        "r10" => "r10b",
        "r11" => "r11b",
        _ => "al",
    }
}

fn bb_asm_label(fn_sym: &str, bb_label: &str) -> String {
    format!(".L{fn_sym}__bb_{}", sanitize_ident(bb_label))
}

fn sanitize_ident(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for (i, ch) in name.chars().enumerate() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            if i == 0 && ch.is_ascii_digit() {
                out.push('_');
            }
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push('_');
    }
    out
}

fn escape_asm_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn mangle_fn_symbol(
    module: &str,
    name: &str,
    abi_version: AbiVersion,
    param_fps: &[String],
    ret_ty: &MirType,
) -> String {
    let sig = format!("({})->{}", param_fps.join(","), ret_ty.abi_fingerprint());
    mangle_symbol(&SymbolKey {
        module_path: module.split("::").map(ToString::to_string).collect(),
        name: name.to_string(),
        abi_version,
        pin_minor_version: false,
        kind: SymbolKind::Function,
        signature: sig,
    })
}
