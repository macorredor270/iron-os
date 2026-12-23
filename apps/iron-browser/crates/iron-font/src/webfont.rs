//! Placeholder until the decoder lands.
use crate::{Coverage, LineMetrics};
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Font {}
impl Font {
    pub fn decode(_: &[u8]) -> Option<Font> {
        None
    }
    pub fn at_weight(&self, _: u16) -> Font {
        self.clone()
    }
    pub fn has_weight_axis(&self) -> bool {
        false
    }
    pub fn has(&self, _: char) -> bool {
        false
    }
    pub fn advance(&self, _: char, _: f32) -> f32 {
        0.0
    }
    pub fn kerning(&self, _: char, _: char, _: f32) -> f32 {
        0.0
    }
    pub fn line_metrics(&self, px: i32) -> LineMetrics {
        crate::line_metrics(px)
    }
    pub fn rasterize(&self, _: char, _: i32) -> Option<Coverage> {
        None
    }
}
