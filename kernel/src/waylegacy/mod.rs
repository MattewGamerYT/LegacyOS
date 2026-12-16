//! WayLegacy: the LegacyOS display server and compositor.
//!
//! Real components:
//!  * `server`     - protocol state machine (objects, requests, events)
//!  * `shm`        - shared pixel pools
//!  * `compositor` - scene graph, focus, move/resize/maximize, hit testing
//!  * `render`     - damage-tracked compositing and presentation to the framebuffer
//!  * `client`     - client library (toolkit) used by native apps
//!  * `apps`/`settings` - native clients
//!
//! Input comes from the real PS/2 keyboard/mouse IRQ queues (press AND release events).

pub mod a11y;
pub mod apps;
pub mod browsy;
pub mod client;
pub mod compositor;
pub mod display;
pub mod files;
pub mod gputest;
pub mod icons;
pub mod render;
pub mod server;
pub mod settings;
pub mod shell;
pub mod shm;
pub mod ui;
pub mod wallpaper;

pub use shell::run;
