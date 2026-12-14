//! A guest's detail tab: its data layer ([`data`]) and its view ([`view`]).

pub mod charts;
pub mod config;
pub mod data;
pub mod snapshots;
pub mod summary;
pub mod view;

pub use data::{DetailClock, DetailData, DetailEvent, DetailKind};
pub use view::{GuestDetail, GuestDetailEvent, Section};
