//! A kernel on its own thread, answering [`Request`]s from any thread.
//!
//! Running and checking cells needs the engine, so those go to the kernel
//! thread one at a time. Reading held values (schema, rows, follow, blob)
//! only needs the shared store and is answered on the caller's thread, so a
//! client can page a table while another cell runs.

use crate::kernel::{Kernel, KernelOptions};
use crate::store::{HandleStore, Origin, display_entry, entry_for_value};
use crossbeam_channel::{Receiver, Sender, unbounded};
use nu_studio_protocol::{ErrorKind, Event, Followed, Request, Response};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

/// Anything that answers protocol requests: an in-process session here, a
/// WebSocket connection later. The conformance suite runs against this.
pub trait Client {
    fn call(&self, request: Request) -> Response;
}

enum Job {
    Request(Request, Sender<Response>),
    Stop,
}

pub struct Session {
    store: Arc<HandleStore>,
    jobs: Sender<Job>,
    events: Receiver<Event>,
    interrupt: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Nushell evaluation recurses deeply; give the kernel thread room.
const KERNEL_STACK_BYTES: usize = 64 * 1024 * 1024;

impl Session {
    pub fn spawn(options: KernelOptions) -> Result<Session, String> {
        let store = Arc::new(HandleStore::default());
        let (event_tx, event_rx) = unbounded();
        let (job_tx, job_rx) = unbounded::<Job>();
        let (ready_tx, ready_rx) = unbounded::<Result<Arc<AtomicBool>, String>>();
        let thread_store = store.clone();
        let thread = std::thread::Builder::new()
            .name("nu-studio-kernel".into())
            .stack_size(KERNEL_STACK_BYTES)
            .spawn(move || {
                let mut kernel = match Kernel::with_store(options, thread_store, Some(event_tx)) {
                    Ok(k) => {
                        let _ = ready_tx.send(Ok(k.interrupt_flag()));
                        k
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                while let Ok(job) = job_rx.recv() {
                    match job {
                        Job::Stop => break,
                        Job::Request(req, reply) => {
                            let resp = match req {
                                Request::RunCell { cell, source } => {
                                    Response::CellDone(kernel.run_cell(&cell, &source))
                                }
                                Request::Check { source } => {
                                    Response::Checked(kernel.check(&source))
                                }
                                Request::ListCells => Response::Cells {
                                    cells: kernel.cells(),
                                },
                                other => Response::error(
                                    ErrorKind::Internal,
                                    format!("not a kernel-thread request: {other:?}"),
                                ),
                            };
                            let _ = reply.send(resp);
                        }
                    }
                }
            })
            .map_err(|e| format!("starting the kernel thread: {e}"))?;
        let interrupt = ready_rx
            .recv()
            .map_err(|_| "the kernel thread stopped while starting".to_string())??;
        Ok(Session {
            store,
            jobs: job_tx,
            events: event_rx,
            interrupt,
            thread: Some(thread),
        })
    }

    /// Events from running cells. Clone the receiver to share it.
    pub fn events(&self) -> Receiver<Event> {
        self.events.clone()
    }

    pub fn store(&self) -> &Arc<HandleStore> {
        &self.store
    }

    fn to_kernel(&self, request: Request) -> Response {
        let (tx, rx) = unbounded();
        if self.jobs.send(Job::Request(request, tx)).is_err() {
            return Response::error(ErrorKind::Internal, "the kernel thread has stopped");
        }
        rx.recv().unwrap_or_else(|_| {
            Response::error(ErrorKind::Internal, "the kernel thread stopped mid-request")
        })
    }

    fn follow(
        &self,
        handle: nu_studio_protocol::HandleId,
        path: Vec<nu_studio_protocol::PathMember>,
    ) -> Response {
        match self.store.follow(handle, &path) {
            Err(resp) => resp,
            Ok((value, code)) => {
                let entry = entry_for_value(
                    value,
                    None,
                    Origin::Follow {
                        parent: handle,
                        path: path.clone(),
                    },
                );
                let config = self.store.config();
                let (new_handle, shared) = self.store.insert(entry);
                let display = display_entry(new_handle, &shared.read(), &config);
                // Scalars and nothing need no handle; don't keep one around.
                let kept = display.handle();
                if kept.is_none() {
                    self.store.remove(new_handle);
                }
                Response::Followed(Followed {
                    parent: handle,
                    path,
                    handle: kept,
                    display,
                    code,
                })
            }
        }
    }
}

impl Client for Session {
    fn call(&self, request: Request) -> Response {
        match request {
            Request::RunCell { .. } | Request::Check { .. } | Request::ListCells => {
                self.to_kernel(request)
            }
            Request::Schema { handle } => self.store.schema(handle),
            Request::Rows {
                handle,
                start,
                count,
            } => self.store.rows(handle, start, count),
            Request::Blob { handle, start, len } => self.store.blob(handle, start, len),
            Request::Follow { handle, path } => self.follow(handle, path),
            Request::Cancel => {
                self.interrupt.store(true, Ordering::Relaxed);
                Response::Ok
            }
            Request::DropHandle { handle } => {
                if self.store.remove(handle) {
                    Response::Ok
                } else {
                    Response::error(
                        ErrorKind::UnknownHandle,
                        format!("no value held as {handle}"),
                    )
                }
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.interrupt.store(true, Ordering::Relaxed);
        let _ = self.jobs.send(Job::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
