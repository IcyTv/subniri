pub mod badge;
pub use badge::{BadgeSize, initials_badge};

pub mod sidebar;
pub use sidebar::Sidebar;

pub mod process_tree;
pub use process_tree::ProcessTree;

pub mod process_overview;

pub mod performance;
pub use performance::PerformancePage;

#[cfg(feature = "systemd")]
pub mod services;
#[cfg(feature = "systemd")]
pub use services::ServicesPage;
