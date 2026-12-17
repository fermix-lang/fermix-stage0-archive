# Fermix Stage-0 自举编译器（历史归档）

> **[English](README.md)** | **简体中文**

**本仓库为 Fermix 早期 Stage-0 Rust 自举编译器的只读历史归档。**

Fermix 已全面完成向 **100% 零 Rust 自举 Stage-1 编译器**（以纯 Fermix 编写、输出严格 ISO C23）的演进。所有活跃的语言规范、编译器、标准库与工具链开发均在以下仓库进行：

- **[fermix-lang/fermix](https://github.com/fermix-lang/fermix)** — 活跃的自举 Stage-1 编译器与语言规范
- **[fermix-lang/fermix-formal](https://github.com/fermix-lang/fermix-formal)** — Lean 4 形式化证明库
- **[fermix-lang/fermix-wheels](https://github.com/fermix-lang/fermix-wheels)** — 真实系统基础设施轮子库
- **[fermix-lang/fermix-os](https://github.com/fermix-lang/fermix-os)** — 纯 Fermix 微内核操作系统

## 归档溯源

- **迁出基线**：`fermix-lang/fermix` 提交 [`ccda06b`](https://github.com/fermix-lang/fermix/commit/ccda06b920b154a30897b9ae74ad0b569271fa57)
- **包含内容**：冻结快照版 `Cargo.toml`、`Cargo.lock`、`crates/*`（11 个 Stage-0 Rust 工作区 crate）、`LICENSE` 与 `LICENSE-MULAN`。
- **维护状态**：历史冻结归档，不再接受新的 Issue、PR 或安全更新。

## 许可证

沿用 `fermix-lang/fermix` 的 Apache-2.0（`LICENSE`）与 MulanPSL-2.0（`LICENSE-MULAN`）双许可证。
