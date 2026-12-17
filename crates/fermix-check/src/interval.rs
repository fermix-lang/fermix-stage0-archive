//! Constant and interval abstract domain for static `where` contract verification.

use crate::diag::ContractVerdict;
use crate::hir::{CmpOp, ContractTerm, Predicate};
use std::collections::BTreeMap;
use std::fmt;

/// Closed integer interval `[min, max]` where `None` denotes `-∞` or `+∞`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval {
    pub min: Option<i128>,
    pub max: Option<i128>,
}

impl Interval {
    /// Unbounded interval `(-∞, +∞)`.
    pub const fn top() -> Self {
        Self {
            min: None,
            max: None,
        }
    }

    /// Exact constant interval `[v, v]`.
    pub const fn constant(v: i128) -> Self {
        Self {
            min: Some(v),
            max: Some(v),
        }
    }

    /// Bounded interval `[lo, hi]`.
    pub const fn range(lo: i128, hi: i128) -> Self {
        Self {
            min: Some(lo),
            max: Some(hi),
        }
    }

    /// Non-negative interval `[0, +∞)`.
    pub const fn non_negative() -> Self {
        Self {
            min: Some(0),
            max: None,
        }
    }

    /// Returns the exact value if this interval is a singleton `[c, c]`.
    pub fn as_const(self) -> Option<i128> {
        match (self.min, self.max) {
            (Some(lo), Some(hi)) if lo == hi => Some(lo),
            _ => None,
        }
    }

    /// Least upper bound (convex hull) used when joining control-flow branches.
    pub fn join(self, other: Self) -> Self {
        let min = match (self.min, other.min) {
            (Some(a), Some(b)) => Some(a.min(b)),
            _ => None,
        };
        let max = match (self.max, other.max) {
            (Some(a), Some(b)) => Some(a.max(b)),
            _ => None,
        };
        Self { min, max }
    }

    /// Greatest lower bound (intersection) used when assuming predicates.
    pub fn meet(self, other: Self) -> Self {
        let min = match (self.min, other.min) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        let max = match (self.max, other.max) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        Self { min, max }
    }

    /// Sound `-fwrapv` 64-bit two's-complement addition (`[i64::MIN, i64::MAX]`).
    ///
    /// Widens conservatively to `Interval::top()` if either operand is unbounded or
    /// any endpoint sum overflows `[i64::MIN, i64::MAX]`.
    #[allow(clippy::should_implement_trait)]
    pub fn add(self, other: Self) -> Self {
        match (self.min, self.max, other.min, other.max) {
            (Some(a), Some(b), Some(c), Some(d)) => match (a.checked_add(c), b.checked_add(d)) {
                (Some(lo), Some(hi)) if in_i64_range(lo) && in_i64_range(hi) => Self::range(lo, hi),
                _ => Self::top(),
            },
            _ => Self::top(),
        }
    }

    /// Sound `-fwrapv` 64-bit two's-complement subtraction (`[i64::MIN, i64::MAX]`).
    ///
    /// Widens conservatively to `Interval::top()` if either operand is unbounded or
    /// any endpoint difference overflows `[i64::MIN, i64::MAX]`.
    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, other: Self) -> Self {
        match (self.min, self.max, other.min, other.max) {
            (Some(a), Some(b), Some(c), Some(d)) => match (a.checked_sub(d), b.checked_sub(c)) {
                (Some(lo), Some(hi)) if in_i64_range(lo) && in_i64_range(hi) => Self::range(lo, hi),
                _ => Self::top(),
            },
            _ => Self::top(),
        }
    }

    /// Sound `-fwrapv` 64-bit two's-complement negation (`[i64::MIN, i64::MAX]`).
    ///
    /// Widens conservatively to `Interval::top()` if unbounded or if `-i64::MIN`
    /// overflows `i64::MAX`.
    #[allow(clippy::should_implement_trait)]
    pub fn neg(self) -> Self {
        match (self.min, self.max) {
            (Some(a), Some(b)) => match (b.checked_neg(), a.checked_neg()) {
                (Some(lo), Some(hi)) if in_i64_range(lo) && in_i64_range(hi) => Self::range(lo, hi),
                _ => Self::top(),
            },
            _ => Self::top(),
        }
    }

    /// Sound `-fwrapv` 64-bit two's-complement multiplication (`[i64::MIN, i64::MAX]`).
    ///
    /// Widens conservatively to `Interval::top()` if either operand is unbounded or
    /// any corner product overflows `[i64::MIN, i64::MAX]`.
    #[allow(clippy::should_implement_trait)]
    pub fn mul(self, other: Self) -> Self {
        match (self.min, self.max, other.min, other.max) {
            (Some(a), Some(b), Some(c), Some(d)) => {
                let (Some(p1), Some(p2), Some(p3), Some(p4)) = (
                    a.checked_mul(c),
                    a.checked_mul(d),
                    b.checked_mul(c),
                    b.checked_mul(d),
                ) else {
                    return Self::top();
                };
                let lo = p1.min(p2).min(p3).min(p4);
                let hi = p1.max(p2).max(p3).max(p4);
                if in_i64_range(lo) && in_i64_range(hi) {
                    Self::range(lo, hi)
                } else {
                    Self::top()
                }
            }
            _ => Self::top(),
        }
    }

    /// Sound abstract bitwise AND (`self & other`) for two's-complement integers.
    ///
    /// If either operand is proven non-negative (`min >= 0`), its sign bit is 0, so the
    /// result is guaranteed non-negative and bounded above by any non-negative operand's
    /// upper bound (or `min(lhs.max, rhs.max)` when both are non-negative). If neither
    /// operand is proven non-negative, falls back to `Interval::top()`.
    pub fn bit_and(self, other: Self) -> Self {
        if let (Some(a), Some(b)) = (self.as_const(), other.as_const()) {
            return Self::constant(a & b);
        }

        let lhs_non_neg = matches!(self.min, Some(lo) if lo >= 0);
        let rhs_non_neg = matches!(other.min, Some(lo) if lo >= 0);

        if !lhs_non_neg && !rhs_non_neg {
            return Self::top();
        }

        let lhs_hi = lhs_non_neg
            .then_some(self.max)
            .flatten()
            .filter(|&hi| hi >= 0);
        let rhs_hi = rhs_non_neg
            .then_some(other.max)
            .flatten()
            .filter(|&hi| hi >= 0);

        let upper = match (lhs_hi, rhs_hi) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        };

        Self {
            min: Some(0),
            max: upper,
        }
    }

    /// Sound abstract bitwise OR (`self | other`) for two's-complement integers.
    ///
    /// When both operands are proven non-negative (`min >= 0`), the sign bit is 0,
    /// `x | y >= max(x, y) >= max(lhs.min, rhs.min)`, and when both upper bounds are
    /// finite, `x | y` is bounded above by `min(bit_mask_upper(max(lhs.max, rhs.max)), lhs.max + rhs.max)`.
    pub fn bit_or(self, other: Self) -> Self {
        if let (Some(a), Some(b)) = (self.as_const(), other.as_const()) {
            return Self::constant(a | b);
        }

        match (self.min, other.min) {
            (Some(lmin), Some(rmin)) if lmin >= 0 && rmin >= 0 => {
                let min = Some(lmin.max(rmin));
                let max = match (self.max, other.max) {
                    (Some(lmax), Some(rmax)) if lmax >= 0 && rmax >= 0 => {
                        let mask_hi = bit_mask_upper(lmax.max(rmax));
                        let sum_hi = lmax.saturating_add(rmax);
                        Some(mask_hi.min(sum_hi))
                    }
                    _ => None,
                };
                Self { min, max }
            }
            _ => Self::top(),
        }
    }

    /// Sound abstract bitwise XOR (`self ^ other`) for two's-complement integers.
    ///
    /// When both operands are proven non-negative (`min >= 0`), the sign bit is 0, so the
    /// result is non-negative and bounded above by `min(bit_mask_upper(max(lhs.max, rhs.max)), lhs.max + rhs.max)`.
    pub fn bit_xor(self, other: Self) -> Self {
        if let (Some(a), Some(b)) = (self.as_const(), other.as_const()) {
            return Self::constant(a ^ b);
        }

        match (self.min, other.min) {
            (Some(lmin), Some(rmin)) if lmin >= 0 && rmin >= 0 => {
                let max = match (self.max, other.max) {
                    (Some(lmax), Some(rmax)) if lmax >= 0 && rmax >= 0 => {
                        let mask_hi = bit_mask_upper(lmax.max(rmax));
                        let sum_hi = lmax.saturating_add(rmax);
                        Some(mask_hi.min(sum_hi))
                    }
                    _ => None,
                };
                Self { min: Some(0), max }
            }
            _ => Self::top(),
        }
    }

    /// Sound abstract right shift (`self >> other`) for non-negative LHS and bounded shift
    /// count `0 <= shift < max_shift` (clamped to at most 63).
    pub fn shr_bounded(self, other: Self, max_shift: u32) -> Self {
        let limit = max_shift.min(63) as i128;
        match (self.min, other.min, other.max) {
            (Some(lmin), Some(smin), Some(smax))
                if lmin >= 0 && smin >= 0 && smin <= smax && smax < limit =>
            {
                let min = Some(lmin >> (smax as u32));
                let max = self.max.filter(|&hi| hi >= 0).map(|hi| hi >> (smin as u32));
                Self { min, max }
            }
            _ => Self::top(),
        }
    }

    /// Sound abstract right shift (`self >> other`) for non-negative LHS and shift count
    /// `0 <= shift < 63`.
    #[allow(clippy::should_implement_trait)]
    pub fn shr(self, other: Self) -> Self {
        self.shr_bounded(other, 63)
    }
}

const I64_MIN: i128 = i64::MIN as i128;
const I64_MAX: i128 = i64::MAX as i128;

#[inline]
const fn in_i64_range(v: i128) -> bool {
    v >= I64_MIN && v <= I64_MAX
}

/// Returns the smallest `(2^k - 1) >= v` for non-negative `v` (or `0` when `v <= 0`).
fn bit_mask_upper(v: i128) -> i128 {
    if v <= 0 {
        return 0;
    }
    let bits = 128 - (v as u128).leading_zeros();
    ((1u128 << bits) - 1) as i128
}

impl fmt::Display for Interval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.min, self.max) {
            (Some(lo), Some(hi)) if lo == hi => write!(f, "[{lo}]"),
            (Some(lo), Some(hi)) => write!(f, "[{lo}, {hi}]"),
            (Some(lo), None) => write!(f, "[{lo}, +inf)"),
            (None, Some(hi)) => write!(f, "(-inf, {hi}]"),
            (None, None) => write!(f, "(-inf, +inf)"),
        }
    }
}

/// Abstract environment tracking integer intervals and symbolic relational facts.
#[derive(Debug, Clone, Default)]
pub struct AbstractEnv {
    pub intervals: BTreeMap<String, Interval>,
    /// Symbolic relations `(lhs_key, op, rhs_key)` known to hold.
    pub relations: Vec<(String, CmpOp, String)>,
}

impl AbstractEnv {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_interval(&mut self, key: impl Into<String>, interval: Interval) {
        let key = key.into();
        // Invalidate stale symbolic relations involving `key` when reassigned.
        self.relations.retain(|(l, _, r)| l != &key && r != &key);
        self.intervals.insert(key, interval);
    }

    pub fn refine_interval(&mut self, key: impl Into<String>, bound: Interval) {
        let key = key.into();
        let current = self.intervals.get(&key).copied().unwrap_or(Interval::top());
        self.intervals.insert(key, current.meet(bound));
    }

    pub fn get_interval(&self, key: &str) -> Interval {
        self.intervals.get(key).copied().unwrap_or(Interval::top())
    }

    pub fn eval_term(&self, term: &ContractTerm) -> Interval {
        match term {
            ContractTerm::Int(v) => Interval::constant(*v),
            ContractTerm::Var(name) => self.get_interval(name),
            ContractTerm::Len(name) => {
                let len_key = format!("{name}.len");
                self.intervals
                    .get(&len_key)
                    .copied()
                    .unwrap_or(Interval::non_negative())
            }
            ContractTerm::Add(a, b) => self.eval_term(a).add(self.eval_term(b)),
            ContractTerm::Sub(a, b) => self.eval_term(a).sub(self.eval_term(b)),
        }
    }

    /// Evaluates a `where` predicate against current intervals and relational facts.
    pub fn eval_predicate(&self, pred: &Predicate) -> (ContractVerdict, String) {
        match pred {
            Predicate::Cmp { op, lhs, rhs } => self.eval_cmp(*op, lhs, rhs),
            Predicate::And(a, b) => {
                let (va, da) = self.eval_predicate(a);
                let (vb, db) = self.eval_predicate(b);
                match (va, vb) {
                    (ContractVerdict::StaticallyProven, ContractVerdict::StaticallyProven) => (
                        ContractVerdict::StaticallyProven,
                        format!("both conjuncts proven ({da}; {db})"),
                    ),
                    (ContractVerdict::StaticallyViolated, _) => (
                        ContractVerdict::StaticallyViolated,
                        format!("left conjunct violated: {da}"),
                    ),
                    (_, ContractVerdict::StaticallyViolated) => (
                        ContractVerdict::StaticallyViolated,
                        format!("right conjunct violated: {db}"),
                    ),
                    _ => (
                        ContractVerdict::RuntimeTrapRequired,
                        format!("requires runtime check ({da}; {db})"),
                    ),
                }
            }
            Predicate::Or(a, b) => {
                let (va, da) = self.eval_predicate(a);
                let (vb, db) = self.eval_predicate(b);
                match (va, vb) {
                    (ContractVerdict::StaticallyProven, _) => (
                        ContractVerdict::StaticallyProven,
                        format!("left disjunct proven: {da}"),
                    ),
                    (_, ContractVerdict::StaticallyProven) => (
                        ContractVerdict::StaticallyProven,
                        format!("right disjunct proven: {db}"),
                    ),
                    (ContractVerdict::StaticallyViolated, ContractVerdict::StaticallyViolated) => (
                        ContractVerdict::StaticallyViolated,
                        format!("both disjuncts violated ({da}; {db})"),
                    ),
                    _ => (
                        ContractVerdict::RuntimeTrapRequired,
                        format!("requires runtime check ({da}; {db})"),
                    ),
                }
            }
        }
    }

    fn eval_cmp(
        &self,
        op: CmpOp,
        lhs: &ContractTerm,
        rhs: &ContractTerm,
    ) -> (ContractVerdict, String) {
        // 1. Check direct symbolic relational facts when both sides are simple keys.
        if let (Some(lk), Some(rk)) = (term_key(lhs), term_key(rhs)) {
            if lk == rk {
                return match op {
                    CmpOp::Eq | CmpOp::Le | CmpOp::Ge => (
                        ContractVerdict::StaticallyProven,
                        format!("reflexive identity {lk} {} {rk}", op.as_str()),
                    ),
                    CmpOp::Ne | CmpOp::Lt | CmpOp::Gt => (
                        ContractVerdict::StaticallyViolated,
                        format!("irreflexive contradiction {lk} {} {rk}", op.as_str()),
                    ),
                };
            }
            if let Some(verdict) = self.check_relation(&lk, op, &rk) {
                let desc = match verdict {
                    ContractVerdict::StaticallyProven => {
                        format!("implied by relational fact on {lk} and {rk}")
                    }
                    ContractVerdict::StaticallyViolated => {
                        format!("contradicted by relational fact on {lk} and {rk}")
                    }
                    ContractVerdict::RuntimeTrapRequired => unreachable!(),
                };
                return (verdict, desc);
            }
        }

        // 2. Evaluate via interval arithmetic.
        let li = self.eval_term(lhs);
        let ri = self.eval_term(rhs);

        let verdict = match op {
            CmpOp::Eq => {
                if let (Some(a), Some(b)) = (li.as_const(), ri.as_const()) {
                    if a == b {
                        ContractVerdict::StaticallyProven
                    } else {
                        ContractVerdict::StaticallyViolated
                    }
                } else if matches!((li.max, ri.min), (Some(lmax), Some(rmin)) if lmax < rmin)
                    || matches!((ri.max, li.min), (Some(rmax), Some(lmin)) if rmax < lmin)
                {
                    ContractVerdict::StaticallyViolated
                } else {
                    ContractVerdict::RuntimeTrapRequired
                }
            }
            CmpOp::Ne => {
                if matches!((li.max, ri.min), (Some(lmax), Some(rmin)) if lmax < rmin)
                    || matches!((ri.max, li.min), (Some(rmax), Some(lmin)) if rmax < lmin)
                {
                    ContractVerdict::StaticallyProven
                } else if let (Some(a), Some(b)) = (li.as_const(), ri.as_const()) {
                    if a == b {
                        ContractVerdict::StaticallyViolated
                    } else {
                        ContractVerdict::StaticallyProven
                    }
                } else {
                    ContractVerdict::RuntimeTrapRequired
                }
            }
            CmpOp::Lt => {
                if matches!((li.max, ri.min), (Some(lmax), Some(rmin)) if lmax < rmin) {
                    ContractVerdict::StaticallyProven
                } else if matches!((li.min, ri.max), (Some(lmin), Some(rmax)) if lmin >= rmax) {
                    ContractVerdict::StaticallyViolated
                } else {
                    ContractVerdict::RuntimeTrapRequired
                }
            }
            CmpOp::Le => {
                if matches!((li.max, ri.min), (Some(lmax), Some(rmin)) if lmax <= rmin) {
                    ContractVerdict::StaticallyProven
                } else if matches!((li.min, ri.max), (Some(lmin), Some(rmax)) if lmin > rmax) {
                    ContractVerdict::StaticallyViolated
                } else {
                    ContractVerdict::RuntimeTrapRequired
                }
            }
            CmpOp::Gt => {
                if matches!((li.min, ri.max), (Some(lmin), Some(rmax)) if lmin > rmax) {
                    ContractVerdict::StaticallyProven
                } else if matches!((li.max, ri.min), (Some(lmax), Some(rmin)) if lmax <= rmin) {
                    ContractVerdict::StaticallyViolated
                } else {
                    ContractVerdict::RuntimeTrapRequired
                }
            }
            CmpOp::Ge => {
                if matches!((li.min, ri.max), (Some(lmin), Some(rmax)) if lmin >= rmax) {
                    ContractVerdict::StaticallyProven
                } else if matches!((li.max, ri.min), (Some(lmax), Some(rmin)) if lmax < rmin) {
                    ContractVerdict::StaticallyViolated
                } else {
                    ContractVerdict::RuntimeTrapRequired
                }
            }
        };

        (
            verdict,
            format!("lhs={li}, rhs={ri} for `{lhs} {} {rhs}`", op.as_str()),
        )
    }

    fn check_relation(&self, lk: &str, op: CmpOp, rk: &str) -> Option<ContractVerdict> {
        for (a, rel_op, b) in &self.relations {
            let known_op = if a == lk && b == rk {
                *rel_op
            } else if a == rk && b == lk {
                rel_op.flip()
            } else {
                continue;
            };
            if implies(known_op, op) {
                return Some(ContractVerdict::StaticallyProven);
            }
            if contradicts(known_op, op) {
                return Some(ContractVerdict::StaticallyViolated);
            }
        }
        None
    }

    /// Refines the abstract environment by assuming `pred` holds.
    pub fn assume_predicate(&mut self, pred: &Predicate) {
        match pred {
            Predicate::And(a, b) => {
                self.assume_predicate(a);
                self.assume_predicate(b);
            }
            Predicate::Or(_, _) => {
                // Disjunction cannot strengthen a single convex interval safely without case-splitting.
            }
            Predicate::Cmp { op, lhs, rhs } => {
                let li = self.eval_term(lhs);
                let ri = self.eval_term(rhs);

                if let Some(lk) = term_key(lhs) {
                    if let Some(bound) = refine_lhs(*op, ri) {
                        self.refine_interval(lk.clone(), bound);
                    }
                    if let Some(rk) = term_key(rhs) {
                        self.relations.push((lk, *op, rk));
                    }
                }
                if let Some(rk) = term_key(rhs)
                    && let Some(bound) = refine_lhs(op.flip(), li)
                {
                    self.refine_interval(rk, bound);
                }
            }
        }
    }

    /// Joins two branch environments conservatively.
    pub fn join(&self, other: &Self) -> Self {
        let mut intervals = BTreeMap::new();
        for (k, v1) in &self.intervals {
            if let Some(v2) = other.intervals.get(k) {
                intervals.insert(k.clone(), v1.join(*v2));
            }
        }
        let relations = self
            .relations
            .iter()
            .filter(|r| other.relations.contains(r))
            .cloned()
            .collect();
        Self {
            intervals,
            relations,
        }
    }
}

/// Substitutes parameter names in a predicate with call-site argument terms.
pub fn substitute_predicate(
    pred: &Predicate,
    var_map: &BTreeMap<String, ContractTerm>,
    len_map: &BTreeMap<String, ContractTerm>,
) -> Predicate {
    match pred {
        Predicate::Cmp { op, lhs, rhs } => Predicate::Cmp {
            op: *op,
            lhs: substitute_term(lhs, var_map, len_map),
            rhs: substitute_term(rhs, var_map, len_map),
        },
        Predicate::And(a, b) => Predicate::And(
            Box::new(substitute_predicate(a, var_map, len_map)),
            Box::new(substitute_predicate(b, var_map, len_map)),
        ),
        Predicate::Or(a, b) => Predicate::Or(
            Box::new(substitute_predicate(a, var_map, len_map)),
            Box::new(substitute_predicate(b, var_map, len_map)),
        ),
    }
}

fn substitute_term(
    term: &ContractTerm,
    var_map: &BTreeMap<String, ContractTerm>,
    len_map: &BTreeMap<String, ContractTerm>,
) -> ContractTerm {
    match term {
        ContractTerm::Var(name) => var_map
            .get(name)
            .cloned()
            .unwrap_or_else(|| ContractTerm::Var(name.clone())),
        ContractTerm::Len(name) => len_map
            .get(name)
            .cloned()
            .unwrap_or_else(|| ContractTerm::Len(name.clone())),
        ContractTerm::Int(v) => ContractTerm::Int(*v),
        ContractTerm::Add(a, b) => ContractTerm::Add(
            Box::new(substitute_term(a, var_map, len_map)),
            Box::new(substitute_term(b, var_map, len_map)),
        ),
        ContractTerm::Sub(a, b) => ContractTerm::Sub(
            Box::new(substitute_term(a, var_map, len_map)),
            Box::new(substitute_term(b, var_map, len_map)),
        ),
    }
}

fn term_key(term: &ContractTerm) -> Option<String> {
    match term {
        ContractTerm::Var(v) => Some(v.clone()),
        ContractTerm::Len(v) => Some(format!("{v}.len")),
        _ => None,
    }
}

fn refine_lhs(op: CmpOp, rhs: Interval) -> Option<Interval> {
    match op {
        CmpOp::Eq => Some(rhs),
        CmpOp::Ne => None,
        CmpOp::Lt => rhs.max.map(|hi| Interval {
            min: None,
            max: Some(hi.saturating_sub(1)),
        }),
        CmpOp::Le => rhs.max.map(|hi| Interval {
            min: None,
            max: Some(hi),
        }),
        CmpOp::Gt => rhs.min.map(|lo| Interval {
            min: Some(lo.saturating_add(1)),
            max: None,
        }),
        CmpOp::Ge => rhs.min.map(|lo| Interval {
            min: Some(lo),
            max: None,
        }),
    }
}

fn implies(known: CmpOp, target: CmpOp) -> bool {
    if known == target {
        return true;
    }
    matches!(
        (known, target),
        (CmpOp::Eq, CmpOp::Le | CmpOp::Ge)
            | (CmpOp::Lt, CmpOp::Le | CmpOp::Ne)
            | (CmpOp::Gt, CmpOp::Ge | CmpOp::Ne)
    )
}

fn contradicts(known: CmpOp, target: CmpOp) -> bool {
    implies(known, target.negate())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_and_non_negative_mask_narrows_unbounded_and_signed() {
        let unbounded = Interval::top();
        let i64_full = Interval::range(i64::MIN as i128, i64::MAX as i128);
        let mask7 = Interval::constant(7);
        let mask255 = Interval::constant(255);

        assert_eq!(unbounded.bit_and(mask7), Interval::range(0, 7));
        assert_eq!(i64_full.bit_and(mask7), Interval::range(0, 7));
        assert_eq!(mask7.bit_and(i64_full), Interval::range(0, 7));
        assert_eq!(i64_full.bit_and(mask255), Interval::range(0, 255));

        // Adding 1 yields [1, 8].
        assert_eq!(
            i64_full.bit_and(mask7).add(Interval::constant(1)),
            Interval::range(1, 8)
        );
    }

    #[test]
    fn bit_and_tightens_upper_bound_when_both_non_negative() {
        let small = Interval::range(0, 3);
        let mask7 = Interval::constant(7);
        assert_eq!(small.bit_and(mask7), Interval::range(0, 3));
        assert_eq!(mask7.bit_and(small), Interval::range(0, 3));

        let non_neg_unbounded = Interval::non_negative();
        assert_eq!(
            non_neg_unbounded.bit_and(Interval::range(0, 255)),
            Interval::range(0, 255)
        );
        assert_eq!(
            non_neg_unbounded.bit_and(Interval::top()),
            Interval::non_negative()
        );
    }

    #[test]
    fn bit_and_negative_or_unproven_sign_stays_top() {
        let i64_full = Interval::range(i64::MIN as i128, i64::MAX as i128);
        assert_eq!(i64_full.bit_and(Interval::constant(-1)), Interval::top());
        assert_eq!(i64_full.bit_and(Interval::constant(-8)), Interval::top());
        assert_eq!(Interval::constant(-8).bit_and(i64_full), Interval::top());
        assert_eq!(i64_full.bit_and(i64_full), Interval::top());
        assert_eq!(Interval::top().bit_and(Interval::top()), Interval::top());

        // Exact constants fold accurately even when negative.
        assert_eq!(
            Interval::constant(-1).bit_and(Interval::constant(-8)),
            Interval::constant(-8)
        );
        assert_eq!(
            Interval::constant(-1).bit_and(Interval::constant(7)),
            Interval::constant(7)
        );
    }

    #[test]
    fn bit_or_and_bit_xor_sound_non_negative_narrowing() {
        let masked = Interval::range(0, 7);
        assert_eq!(masked.bit_or(Interval::constant(1)), Interval::range(1, 7));
        assert_eq!(
            Interval::range(0, 5).bit_or(Interval::constant(1)),
            Interval::range(1, 6)
        );
        assert_eq!(masked.bit_xor(Interval::constant(3)), Interval::range(0, 7));

        // Negative operand cannot guarantee non-negative result.
        let i64_full = Interval::range(i64::MIN as i128, i64::MAX as i128);
        assert_eq!(i64_full.bit_or(Interval::constant(1)), Interval::top());
        assert_eq!(i64_full.bit_xor(Interval::constant(1)), Interval::top());
    }

    #[test]
    fn shr_sound_non_negative_and_bounded_shift() {
        assert_eq!(
            Interval::range(8, 31).shr(Interval::constant(2)),
            Interval::range(2, 7)
        );
        assert_eq!(
            Interval::range(0, 255).shr(Interval::range(1, 3)),
            Interval::range(0, 127)
        );
        // Negative LHS or out-of-range shift falls back to top.
        assert_eq!(
            Interval::range(-8, 31).shr(Interval::constant(2)),
            Interval::top()
        );
        assert_eq!(
            Interval::range(0, 255).shr(Interval::constant(-1)),
            Interval::top()
        );
        assert_eq!(
            Interval::range(0, 255).shr(Interval::constant(63)),
            Interval::top()
        );
        assert_eq!(
            Interval::range(0, 255).shr_bounded(Interval::constant(32), 32),
            Interval::top()
        );
    }

    #[test]
    fn fwrapv_overflow_widens_add_sub_neg_mul_to_top() {
        let i64_min = i64::MIN as i128;
        let i64_max = i64::MAX as i128;

        // #34 G3 witness: [1, I64_MAX] + [1, 1] wraps to I64_MIN < 0 under -fwrapv,
        // so it must widen to Top instead of falsely proving > 0.
        let pos_to_max = Interval::range(1, i64_max);
        assert_eq!(pos_to_max.add(Interval::constant(1)), Interval::top());

        let mut env = AbstractEnv::new();
        env.set_interval("x", pos_to_max);
        let pred = Predicate::Cmp {
            op: CmpOp::Gt,
            lhs: ContractTerm::Add(
                Box::new(ContractTerm::Var("x".into())),
                Box::new(ContractTerm::Int(1)),
            ),
            rhs: ContractTerm::Int(0),
        };
        let (verdict, _) = env.eval_predicate(&pred);
        assert_eq!(verdict, ContractVerdict::RuntimeTrapRequired);

        // Negation of I64_MIN overflows I64_MAX and wraps to I64_MIN.
        assert_eq!(Interval::constant(i64_min).neg(), Interval::top());
        assert_eq!(Interval::range(i64_min, 0).neg(), Interval::top());

        // Subtraction underflowing I64_MIN or overflowing I64_MAX widens to Top.
        assert_eq!(
            Interval::constant(i64_min).sub(Interval::constant(1)),
            Interval::top()
        );
        assert_eq!(
            Interval::range(0, i64_max).sub(Interval::constant(-1)),
            Interval::top()
        );

        // Overflowing multiplication widens to Top.
        assert_eq!(
            Interval::constant(i64_max).mul(Interval::constant(2)),
            Interval::top()
        );
        assert_eq!(
            Interval::constant(i64_min).mul(Interval::constant(-1)),
            Interval::top()
        );
        assert_eq!(
            Interval::range(1_000_000_000_000, 1_000_000_000_000)
                .mul(Interval::range(1_000_000_000_000, 1_000_000_000_000)),
            Interval::top()
        );

        // Half-bounded intervals cannot guarantee wrap-free arithmetic.
        assert_eq!(
            Interval::non_negative().add(Interval::constant(1)),
            Interval::top()
        );
        assert_eq!(
            Interval::non_negative().sub(Interval::constant(1)),
            Interval::top()
        );
        assert_eq!(Interval::non_negative().neg(), Interval::top());
    }

    #[test]
    fn fwrapv_non_overflowing_intervals_remain_tight() {
        let i64_min = i64::MIN as i128;
        let i64_max = i64::MAX as i128;

        assert_eq!(
            Interval::range(1, 10).add(Interval::range(2, 3)),
            Interval::range(3, 13)
        );
        assert_eq!(
            Interval::range(0, i64_max - 1).add(Interval::constant(1)),
            Interval::range(1, i64_max)
        );
        assert_eq!(
            Interval::range(i64_min + 1, 0).sub(Interval::constant(1)),
            Interval::range(i64_min, -1)
        );
        assert_eq!(Interval::range(-10, 5).neg(), Interval::range(-5, 10));
        assert_eq!(
            Interval::range(-i64_max, i64_max).neg(),
            Interval::range(-i64_max, i64_max)
        );
        assert_eq!(
            Interval::range(-3, 4).mul(Interval::range(-2, 5)),
            Interval::range(-15, 20)
        );
    }
}
