//! Background decoding: each session's reader lives on its own worker thread.
//!
//! The worker opens, decodes, seeks and drops the reader on one thread, so
//! thread-affine readers (for example COM-based platform readers) keep their
//! creating-thread contract. Decoded items cross to the host thread through a
//! bounded channel. Commands arrive on a separate channel and are checked before
//! every decode step, so a seek or shutdown waits for at most one reader call.

use crate::registry::{Factories, InputCandidate, OpenedInput};
use crate::{Error, MediaFrame, Reader, Result, SelectedComponents};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError},
    thread::{self, JoinHandle},
    time::Duration,
};

/// Decoded items the worker may run ahead of the host's presentation queues.
const DECODE_AHEAD: usize = 16;

enum Command {
    Open(InputCandidate),
    Start,
    Seek(Duration),
}

enum Message {
    Opened(Result<(crate::MediaInfo, SelectedComponents)>),
    Frame(Result<Option<MediaFrame>>),
    Seeked(Result<()>),
}

/// Host-side handle to a session's decode thread. Dropping it joins the thread.
pub(crate) struct DecodeWorker {
    commands: Option<Sender<Command>>,
    output: Option<Receiver<Message>>,
    thread: Option<JoinHandle<()>>,
}

fn stopped() -> Error {
    Error::Backend("decode worker stopped unexpectedly".into())
}

fn protocol() -> Error {
    Error::Backend("decode worker returned an unexpected reply".into())
}

impl DecodeWorker {
    pub(crate) fn spawn(factories: Factories, path: PathBuf) -> Result<Self> {
        let (commands, command_rx) = mpsc::channel();
        let (output_tx, output) = mpsc::sync_channel(DECODE_AHEAD);
        let thread = thread::Builder::new()
            .name("media-decode".into())
            .spawn(move || run(&factories, &path, &command_rx, &output_tx))?;
        Ok(Self {
            commands: Some(commands),
            output: Some(output),
            thread: Some(thread),
        })
    }

    fn send(&self, command: Command) -> Result<()> {
        self.commands
            .as_ref()
            .ok_or_else(stopped)?
            .send(command)
            .map_err(|_| stopped())
    }

    fn receive(&self) -> Result<Message> {
        self.output
            .as_ref()
            .ok_or_else(stopped)?
            .recv()
            .map_err(|_| stopped())
    }

    /// Opens a candidate on the worker, replacing (and dropping) any earlier attempt.
    pub(crate) fn open(&mut self, candidate: InputCandidate) -> Result<OpenedInput> {
        self.send(Command::Open(candidate))?;
        match self.receive()? {
            Message::Opened(result) => {
                result.map(|(info, selected)| OpenedInput { info, selected })
            }
            _ => Err(protocol()),
        }
    }

    /// Starts decoding ahead with the most recently opened reader.
    pub(crate) fn start(&mut self) -> Result<()> {
        self.send(Command::Start)
    }

    /// Returns the next decoded item, waiting only if the worker has not produced it yet.
    pub(crate) fn next(&mut self) -> Result<Option<MediaFrame>> {
        match self.receive()? {
            Message::Frame(result) => result,
            _ => Err(protocol()),
        }
    }

    /// Seeks the reader and discards every item decoded before the seek.
    pub(crate) fn seek(&mut self, position: Duration) -> Result<()> {
        self.send(Command::Seek(position))?;
        loop {
            match self.receive()? {
                Message::Frame(_) => {}
                Message::Seeked(result) => return result,
                Message::Opened(_) => return Err(protocol()),
            }
        }
    }
}

impl Drop for DecodeWorker {
    fn drop(&mut self) {
        // Disconnecting both channels unblocks a worker waiting to send or receive.
        drop(self.commands.take());
        drop(self.output.take());
        if let Some(thread) = self.thread.take() {
            // A panicking reader already reported through the disconnected channel.
            let _ = thread.join();
        }
    }
}

fn run(
    factories: &Factories,
    path: &std::path::Path,
    commands: &Receiver<Command>,
    output: &SyncSender<Message>,
) {
    let mut reader: Option<Box<dyn Reader>> = None;
    let mut decoding = false;
    loop {
        let command = if decoding {
            match commands.try_recv() {
                Ok(command) => Some(command),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return,
            }
        } else {
            match commands.recv() {
                Ok(command) => Some(command),
                Err(_) => return,
            }
        };
        let message =
            match command {
                Some(Command::Open(candidate)) => {
                    decoding = false;
                    // Release the previous attempt before opening the next one.
                    reader = None;
                    Message::Opened(factories.open_input(path, candidate).map(
                        |(opened, selected)| {
                            let info = *opened.info();
                            reader = Some(opened);
                            (info, selected)
                        },
                    ))
                }
                Some(Command::Start) => {
                    decoding = reader.is_some();
                    continue;
                }
                Some(Command::Seek(position)) => {
                    let result = reader.as_mut().map_or_else(
                        || Err(Error::InvalidState("no open input".into())),
                        |reader| reader.seek(position),
                    );
                    decoding = result.is_ok();
                    Message::Seeked(result)
                }
                None => {
                    let Some(input) = reader.as_mut() else {
                        decoding = false;
                        continue;
                    };
                    let item = input.next();
                    decoding = matches!(item, Ok(Some(_)));
                    Message::Frame(item)
                }
            };
        if output.send(message).is_err() {
            return;
        }
    }
}
