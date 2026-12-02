//! Single-threaded PDF engine with an async request channel.
//!
//! PDFium is not thread-safe and `pdfium-render` keeps global bindings, so all
//! PDF work is serialised on one dedicated thread. Tool handlers await a
//! `oneshot` instead of blocking a Tokio worker.
//!
//! A panic inside a PDF call is caught and converted into a tool error. A
//! malformed document can therefore fail one call without taking the MCP
//! server down.

pub mod binding;
pub mod cache;
pub mod images;
pub mod ops;
pub mod types;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use pdfium_render::prelude::Pdfium;
use tokio::sync::{mpsc, oneshot};

use crate::config::Config;
use crate::error::{ToolError, ToolResult};

use ops::Core;
use types::{
    ImageOutcome, ImageRequest, InfoOutcome, InfoRequest, ReadOutcome, ReadRequest, SearchOutcome,
    SearchRequest,
};

type Job = Box<dyn FnOnce(&mut Core) + Send + 'static>;

/// Handle used by tool handlers to reach the engine thread.
#[derive(Clone)]
pub struct Engine {
    jobs: mpsc::Sender<Job>,
}

impl Engine {
    /// Starts the engine thread and takes ownership of the PDFium bindings.
    pub fn spawn(config: Arc<Config>, pdfium: Pdfium) -> ToolResult<Self> {
        let (jobs, mut queue) = mpsc::channel::<Job>(32);

        std::thread::Builder::new()
            .name("pdfium-engine".to_string())
            .spawn(move || {
                let mut core = Core::new(config, pdfium);
                while let Some(job) = queue.blocking_recv() {
                    // `submit` already guards each job; this is the last line of
                    // defence for a panic raised while building the reply.
                    if catch_unwind(AssertUnwindSafe(|| job(&mut core))).is_err() {
                        tracing::error!("pdf engine recovered from a panic");
                    }
                    let (pages, bytes, hits, misses) = core.cache_stats();
                    tracing::debug!(pages, bytes, hits, misses, "page cache");
                }
                tracing::debug!("pdf engine stopped");
            })
            .map_err(|err| ToolError::EngineUnavailable {
                detail: format!("could not start the PDF engine thread: {err}"),
            })?;

        Ok(Self { jobs })
    }

    /// Reads page text.
    pub async fn read(&self, request: ReadRequest) -> ToolResult<ReadOutcome> {
        self.submit(move |core| core.read(request)).await
    }

    /// Searches page text.
    pub async fn search(&self, request: SearchRequest) -> ToolResult<SearchOutcome> {
        self.submit(move |core| core.search(request)).await
    }

    /// Collects document information.
    pub async fn info(&self, request: InfoRequest) -> ToolResult<InfoOutcome> {
        self.submit(move |core| core.info(request)).await
    }

    /// Extracts embedded images.
    pub async fn images(&self, request: ImageRequest) -> ToolResult<ImageOutcome> {
        self.submit(move |core| core.extract_images(request)).await
    }

    async fn submit<T, F>(&self, work: F) -> ToolResult<T>
    where
        F: FnOnce(&mut Core) -> ToolResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let (reply, response) = oneshot::channel::<ToolResult<T>>();
        let job: Job = Box::new(move |core: &mut Core| {
            if reply.is_closed() {
                return;
            }
            let result = catch_unwind(AssertUnwindSafe(|| work(core)))
                .unwrap_or_else(|payload| Err(ToolError::EnginePanic(panic_message(payload))));
            let _ = reply.send(result);
        });

        self.jobs.try_send(job).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => ToolError::Busy,
            mpsc::error::TrySendError::Closed(_) => ToolError::WorkerGone,
        })?;

        response.await.map_err(|_| ToolError::WorkerGone)?
    }
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        return (*message).to_string();
    }
    if let Some(message) = payload.downcast_ref::<String>() {
        return message.clone();
    }
    "unknown panic payload".to_string()
}
