//! Workspace state is shared, but an iOS client cannot load libghostty-vt.
use super::{Colors, KeyInput, MouseInput, Position, Row, Screen};

const UNAVAILABLE: &str = "The terminal is available on desktop only";

pub fn verify() -> Result<(), String> { Err(UNAVAILABLE.into()) }

// No instance can exist. Keep shared callers type-checked without simulating a VT.
pub enum Vt {}

impl Vt {
    pub fn new(_: u16, _: u16, _: &Colors) -> Result<Self, String> { Err(UNAVAILABLE.into()) }
    pub fn set_colors(&mut self, _: &Colors) { match *self {} }
    pub fn write(&mut self, _: &[u8]) -> Vec<u8> { match *self {} }
    pub fn resize(&mut self, _: u16, _: u16, _: (u32, u32)) -> bool { match *self {} }
    pub fn size(&self) -> (u16, u16) { match *self {} }
    pub fn mode(&self, _: u16) -> bool { match *self {} }
    pub fn mouse_tracking(&self) -> bool { match *self {} }
    pub fn viewport(&mut self) -> Result<Screen, String> { match *self {} }
    pub fn encode_key(&mut self, _: &KeyInput) -> Vec<u8> { match *self {} }
    pub fn encode_paste(&self, _: &str) -> Vec<u8> { match *self {} }
    pub fn encode_mouse(&mut self, _: &MouseInput) -> Option<Vec<u8>> { match *self {} }
    pub fn position(&self) -> Position { match *self {} }
    pub fn mark(&mut self) -> Result<u64, String> { match *self {} }
    pub fn mark_at(&mut self, _: u64) -> Option<u64> { match *self {} }
    pub fn mark_row(&self, _: u64) -> Option<u64> { match *self {} }
    pub fn unmark(&mut self, _: u64) { match *self {} }
    pub fn capture(&self, _: u64, _: u64) -> Result<Vec<Row>, String> { match *self {} }
}