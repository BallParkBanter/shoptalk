//! A gomon call: the media API seat plus the LiveKit room.
//!
//! The engine of the web's `InCall` and the mobile `use_call.ts`: redeem the
//! join URL's code, take a seat (`/join`), connect LiveKit with the token that
//! comes back, and keep the server's snapshot fresh off the event stream.

use std::ops::Deref;
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;
use tokio::task::AbortHandle;

use crate::error::{GomonError, Result};
use crate::media::{self, Call, MediaApi};
use crate::room::{CallUpdate, Room};

pub struct CallSession {
    room: Arc<Room>,
    api: MediaApi,
    call_id: String,
    connection_id: String,
    snapshot: Arc<Mutex<Option<Call>>>,
    tasks: [AbortHandle; 2],
}

/// Room methods (`subscribe`, `unmute`, `start_video`, …) are the call's.
impl Deref for CallSession {
    type Target = Room;
    fn deref(&self) -> &Room {
        &self.room
    }
}

impl CallSession {
    /// Joins from a plugin `join_url`. `device_id` identifies this app run
    /// (the mobile client uses `matras-<random>`), so the server can tell a
    /// rejoin from a second device.
    pub async fn join(
        client: &mattermost_api::Client,
        join_url: &str,
        device_id: &str,
    ) -> Result<Arc<CallSession>> {
        let target = media::parse_join_url(join_url)
            .ok_or_else(|| GomonError::Protocol("not a gomon join url".into()))?;
        let api = MediaApi::new(client.http().clone(), target.origin);
        let redeemed = api.redeem(&target.code).await?;
        let call_id = redeemed.call_id.unwrap_or(target.call_id);
        Self::join_with(api, &call_id, device_id).await
    }

    /// Joins with an already-redeemed [`MediaApi`] — a rejoin after the
    /// network dropped, since a code cannot be redeemed twice.
    pub async fn join_with(
        api: MediaApi,
        call_id: &str,
        device_id: &str,
    ) -> Result<Arc<CallSession>> {
        let seat = api.join(call_id, device_id).await?;
        let room = match Room::connect(&seat.livekit_url, &seat.token).await {
            Ok(room) => room,
            Err(e) => {
                // Give the seat back, or it lingers until the server notices.
                let _ = api.leave(&seat.connection_id).await;
                return Err(e);
            }
        };

        let snapshot: Arc<Mutex<Option<Call>>> = Arc::default();
        let wake = Arc::new(Notify::new());
        // Events are only a wake-up; bursts coalesce in the Notify.
        let watcher = {
            let (api, wake, device_id) = (api.clone(), wake.clone(), device_id.to_string());
            tokio::spawn(async move { api.watch(&device_id, || wake.notify_one()).await })
        };
        let refresher = {
            let (api, call_id) = (api.clone(), call_id.to_string());
            let (snapshot, updates) = (snapshot.clone(), Arc::downgrade(&room));
            tokio::spawn(async move {
                loop {
                    match api.call(&call_id).await {
                        Ok(call) => {
                            *snapshot.lock().unwrap() = Some(call.clone());
                            let Some(room) = updates.upgrade() else {
                                return;
                            };
                            room.emit(CallUpdate::Snapshot(Box::new(call)));
                        }
                        Err(e) => tracing::debug!(error = %e, "gomon: snapshot failed"),
                    }
                    wake.notified().await;
                }
            })
        };

        Ok(Arc::new(CallSession {
            room,
            api,
            call_id: call_id.to_string(),
            connection_id: seat.connection_id,
            snapshot,
            tasks: [watcher.abort_handle(), refresher.abort_handle()],
        }))
    }

    pub fn room(&self) -> &Arc<Room> {
        &self.room
    }

    pub fn api(&self) -> &MediaApi {
        &self.api
    }

    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// Our seat, and our LiveKit identity.
    pub fn connection_id(&self) -> &str {
        &self.connection_id
    }

    /// The latest server snapshot; [`CallUpdate::Snapshot`] carries the next.
    pub fn snapshot(&self) -> Option<Call> {
        self.snapshot.lock().unwrap().clone()
    }

    pub async fn raise_hand(&self, raised: bool) -> Result<()> {
        self.api.hand(&self.call_id, raised).await
    }

    /// A reaction key from [`crate::conf::REACTIONS`].
    pub async fn react(&self, reaction: &str) -> Result<()> {
        self.api
            .react(&self.call_id, reaction, &self.connection_id)
            .await
    }

    /// Leaves: the seat first, so others see us go at once, then the room.
    pub async fn leave(&self) -> Result<()> {
        self.stop_tasks();
        if let Err(e) = self.api.leave(&self.connection_id).await {
            tracing::debug!(error = %e, "gomon: leave");
        }
        self.room.leave().await
    }

    /// Ends the call for everyone (host / co-host). Already ending or ended
    /// — another moderator was faster — counts as done.
    pub async fn end_for_all(&self) -> Result<()> {
        match self.api.end(&self.call_id).await {
            Err(e) if e.code() != Some("invalid_transition") => return Err(e),
            _ => {}
        }
        self.stop_tasks();
        self.room.leave().await
    }

    fn stop_tasks(&self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Drop for CallSession {
    fn drop(&mut self) {
        self.stop_tasks();
    }
}

/// The app spawns joins on its runtime, so they must stay `Send`; this fails
/// to compile if a guard is ever held across an `await` again.
#[allow(dead_code, unreachable_code, clippy::diverging_sub_expression)]
fn join_futures_are_send(client: &mattermost_api::Client, api: MediaApi) {
    fn send<T: Send>(_: T) {}
    send(CallSession::join(client, "", ""));
    send(CallSession::join_with(api, "", ""));
}
