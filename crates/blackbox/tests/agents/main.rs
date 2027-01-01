//! A real Claude Code on a real model served by Ollama, never a scripted or recorded one. Skipped
//! unless `BLACKBOX_MODEL_URL` and `BLACKBOX_MODEL` are set; `claude` has to be on `PATH`.
//! Assertions are on files, tool events and states, never on the model's words.

mod agent;
mod approval;
mod control;
mod delivery;
mod drain;
mod queue;
mod restart;
mod second;
