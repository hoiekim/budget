//! The client's calculation library (`src/client/lib/hooks/calculation/`),
//! ported so the server can answer with the same figures the app shows
//! without running JavaScript. The browser keeps computing its own; the CI
//! check `scripts/calculation-conformance.test.ts` runs both on the same
//! inputs and fails on any difference, so a change to one must be made to
//! the other.
//!
//! The port keeps JavaScript's semantics where they decide a figure: maps
//! iterate in insertion order (floating-point sums depend on it), dates are
//! local to the process time zone (`TZ`), and comparisons with an invalid
//! date are false.

pub mod accounts;
pub mod bar;
pub mod benchmark;
pub mod budgets;
pub mod holdings;
pub mod inputs;
pub mod portfolio;
pub mod view_date;
