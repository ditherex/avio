//! Bounded packet / frame queues between the demux thread and the decoder,
//! and between the decoder and the render thread.

use crate::hw_frame::HwFrame;
use crossbeam_channel::{bounded, Receiver, Sender};

/// A bounded ring-buffer of decoded [`HwFrame`]s.
///
/// The decode thread pushes frames; the render thread pops them.
pub struct FrameQueue {
    tx: Sender<HwFrame>,
    rx: Receiver<HwFrame>,
}

impl FrameQueue {
    /// Create a queue that holds at most `capacity` frames before the sender
    /// blocks (back-pressure).
    pub fn new(capacity: usize) -> Self {
        let (tx, rx) = bounded(capacity);
        Self { tx, rx }
    }

    /// Clone the sender so the decode thread can push frames.
    pub fn sender(&self) -> Sender<HwFrame> {
        self.tx.clone()
    }

    /// Clone the receiver so the render thread can pop frames.
    pub fn receiver(&self) -> Receiver<HwFrame> {
        self.rx.clone()
    }
}
