//! The models feature observed through a whole application: the model
//! commands over the session the shell builds, and the cases whose outcome
//! another part carries out (the project history undoing a model's save, the
//! shell answering what the Models workspace raised in a frame).

#[cfg(not(target_arch = "wasm32"))]
mod browser_path;
mod commands;
mod curve_size;
mod datasheet_points;
#[cfg(not(target_arch = "wasm32"))]
mod gf180_kit;
mod library_devices;
mod model_files;
mod model_history;
mod moved_project;
mod parts_lists;
#[cfg(not(target_arch = "wasm32"))]
mod placing;
mod ratings;
mod search;
mod studio;
