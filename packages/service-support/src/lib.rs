//! Internal validation shared by the standalone service tools. No CLI delegation.
pub mod borg;
pub mod persistence;

#[derive(Debug)]
pub enum CredentialState {
    Ready,
    Missing,
    Invalid(String),
}
