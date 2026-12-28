//! Model providers for Stewpot.
//!
//! Each provider implements [`stewpot_core::provider::ModelProvider`] and
//! translates the provider-neutral conversation types to and from one model API
//! (MDL-1):
//!
//! - [`AnthropicProvider`] (`anthropic`): the Claude Messages API, streamed, with
//!   prompt caching on the system prompt and tool list (MDL-5).
//! - [`OpenAiProvider`] (`openai` or any configured ID): OpenAI-compatible Chat
//!   Completions, including local endpoints without an API key (MDL-4).
//! - [`ChatGptProvider`] (`chatgpt`): the Responses API on the user's own ChatGPT plan, after
//!   signing in with ChatGPT.
//! - [`speech`]: recordings into text, by a server with the OpenAI API.
//! - [`FakeProvider`] (`fake`): a scripted model for tests and deterministic
//!   replay (SDK-9).
//!
//! Retries and fallbacks (MDL-3) live in
//! [`stewpot_core::provider::RetryingProvider`]; providers here classify errors so
//! it can decide.

#![warn(missing_docs)]
#![forbid(unsafe_code)]

pub mod anthropic;
pub mod chatgpt;
pub mod fake;
mod http;
pub mod openai;
mod plugin;
pub mod pricing;
pub mod speech;
pub mod sse;

pub use chatgpt::ChatGptProvider;
pub use anthropic::{AnthropicProvider, ANTHROPIC_VERSION, DEFAULT_ANTHROPIC_BASE_URL, DEFAULT_ANTHROPIC_MODEL};
pub use fake::{FakeProvider, FakeScript, FakeScriptError, FakeStep, FakeToolCall, SCRIPT_EXHAUSTED_TEXT};
pub use plugin::Apis;
pub use openai::{OpenAiProvider, DEFAULT_OPENAI_BASE_URL};
