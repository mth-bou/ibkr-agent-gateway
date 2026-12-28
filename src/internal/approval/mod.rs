//! Approval records for order workflows.

pub mod model;
pub mod service;

pub use model::{ApprovalId, ApprovalPurpose, ApprovalRecord, ApprovalStatus};
pub use service::ApprovalService;
