//! Acting on a service: Kubernetes rollouts, CI pipelines, registered commands, and the recipe
//! engine behind Utils and request variables.

pub mod ci;
pub mod ci_guard;
pub mod commands;
pub mod kube;
pub mod load;
pub(crate) mod burst;
pub mod recipes;
