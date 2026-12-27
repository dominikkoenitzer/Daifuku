//! Pure logic for Daifuku: nothing in this crate calls Win32, so all of it is
//! tested on any machine, desktop or not.
//!
//! - [`grid`] turns a count and a monitor into one rectangle per terminal.
//! - [`state`] turns a stream of agent hook events into a state per window.
//! - [`config`] is the config file and its schema.
//! - [`hotkey`] parses `ctrl + alt + return`.
//! - [`protocol`] is what travels over the daemon's pipes.
//! - [`agents`] adds and removes Daifuku's hooks for Claude Code and Codex.
//! - [`task`] is the scheduled task that starts the daemon at logon.
//! - [`saved`] is what the daemon keeps across a restart.
//! - [`path_list`] adds a folder to a `PATH` value and takes it out again.
//! - [`peer`] is one agent terminal opened on its own with `daifuku spawn`.
//! - [`usage`] is how much of its limits an account has used.
//! - [`backlog`] is the markdown file of tasks a fleet works through.

/// Reads a struct from an object only, where the derive also reads a list field by field. The struct carries `#[serde(remote = "Self")]`, so its derive writes the two functions this wraps.
macro_rules! object_only {
    ($($name:ident),+ $(,)?) => {$(
        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Object;
                impl<'de> serde::de::Visitor<'de> for Object {
                    type Value = $name;
                    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        f.write_str(concat!("struct ", stringify!($name)))
                    }
                    fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<$name, A::Error> {
                        $name::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    }
                }
                deserializer.deserialize_map(Object)
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                $name::serialize(self, serializer)
            }
        }
    )+};
}

pub mod access;
pub mod agents;
pub mod backlog;
pub mod config;
pub mod geometry;
pub mod grid;
pub mod hotkey;
pub mod monitor;
pub mod path_list;
pub mod peer;
pub mod protocol;
pub mod saved;
pub mod state;
pub mod task;
pub mod usage;

pub use geometry::Rect;
