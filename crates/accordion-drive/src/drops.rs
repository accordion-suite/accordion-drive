//! Files sent through a link by people without an account (decision 41 in
//! the `accordion` repo's `docs/decisions`).
//!
//! A link to a folder can take files as well as, or instead of, showing
//! them. Before sending, a visitor gives a name, and Accordion keeps a guest
//! session for them: a random token in a cookie on the links name, stored
//! only as a hash. A guest sees what they sent, and can take each file back
//! until someone changes it.
//!
//! A file arrives through core's resumable uploads, started by the link's
//! maker into the folder owner's storage. It's saved in the folder at once,
//! or held for review when the link says so. Held files stay core uploads,
//! outside the folder, until someone who can add files there accepts or
//! deletes them.

use std::fmt::Write as _;
use std::net::SocketAddr;

use accordion_core::db::Database;
use accordion_core::db::rusqlite::{self, OptionalExtension, Row};
use accordion_core::events::{Action, Actor, NewEvent, Via};
use accordion_core::live::{self, Hint};
use accordion_core::sql_now;
use accordion_core::storage::{self, Access, ContentHash, Item, ItemKind, Sent, Storage};
use accordion_module::{ApiError, Authenticated};
use accordion_types::{ItemId, LinkId, UploadId};
use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, Form, Path, State};
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use base64ct::{Base64UrlUnpadded, Encoding};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::DriveState;
use crate::api::{self, ItemView};
use crate::link_pages::{LinkPages, Reached, escape, see_other, size};
use crate::links::Link;

/// The guest session's cookie, on the link's own addresses.
const GUEST_COOKIE: &str = "accordion_guest";

/// How long a guest session lasts in the browser when the link never
/// expires. The session itself lasts as long as the link.
const GUEST_FOR_SECS: u64 = 30 * 24 * 60 * 60;

/// A name a guest gives, in characters.
const MAX_GUEST_NAME: usize = 50;

/// Writes from the link pages' script carry this header, which a form on
/// another site can't send.
const SCRIPT_HEADER: &str = "x-accordion-guest";

/// Each piece of an upload, at most. The script sends pieces this size.
pub(crate) const PIECE_LEN: u64 = 8 * 1024 * 1024;

/// A guest's row, by its ID.
#[derive(Clone, Debug)]
pub(crate) struct Guest {
    id: Vec<u8>,
    pub name: String,
}

/// Where a file sent through a link is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SentState {
    /// Still arriving.
    Sending,
    /// Waiting for review.
    Held,
    /// In the folder.
    Saved,
}

impl SentState {
    fn from_text(text: &str) -> Self {
        match text {
            "held" => Self::Held,
            "saved" => Self::Saved,
            _ => Self::Sending,
        }
    }
}

/// A file sent through a link.
#[derive(Clone, Debug)]
pub(crate) struct SentFile {
    /// Its upload's ID.
    pub id: UploadId,
    pub link: LinkId,
    guest: Option<Vec<u8>>,
    pub sender: String,
    pub folder: ItemId,
    pub name: String,
    pub size: u64,
    pub state: SentState,
    pub item: Option<ItemId>,
    hash: Option<ContentHash>,
    pub created_at: String,
}

const SENT_COLUMNS: &str =
    "id, link_id, guest_id, sender, folder_id, name, size, state, item_id, hash, created_at";

fn sent_from_row(row: &Row<'_>) -> rusqlite::Result<SentFile> {
    let hash: Option<Vec<u8>> = row.get(9)?;
    Ok(SentFile {
        id: UploadId::from_uuid(row.get(0)?),
        link: LinkId::from_uuid(row.get(1)?),
        guest: row.get(2)?,
        sender: row.get(3)?,
        folder: ItemId::from_uuid(row.get(4)?),
        name: row.get(5)?,
        size: u64::try_from(row.get::<_, i64>(6)?).unwrap_or(0),
        state: SentState::from_text(&row.get::<_, String>(7)?),
        item: row.get::<_, Option<_>>(8)?.map(ItemId::from_uuid),
        hash: hash.and_then(|hash| Some(ContentHash(hash.try_into().ok()?))),
        created_at: row.get(10)?,
    })
}

/// Drive's guests and what they sent. Cloning it is cheap.
#[derive(Clone)]
pub(crate) struct Drops {
    db: Database,
}

impl Drops {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    /// Starts a guest session for `link`, and returns its token, which
    /// only the guest's browser keeps.
    async fn add_guest(&self, link: LinkId, name: String) -> Result<String, storage::Error> {
        let mut id = [0; 16];
        getrandom::fill(&mut id).expect("the operating system's random number generator works");
        let token = random_token();
        let hash = hash(&token);
        self.db
            .write(move |tx| {
                tx.execute(
                    concat!(
                        "INSERT INTO drive_link_guests (id, link_id, token_hash, name, created_at)
                         VALUES (?1, ?2, ?3, ?4, ",
                        sql_now!(),
                        ")"
                    ),
                    (id.to_vec(), link.as_uuid(), hash, name),
                )?;
                Ok::<_, storage::Error>(())
            })
            .await?;
        Ok(token)
    }

    /// The guest whose token is `token`, for `link`.
    async fn guest(&self, link: LinkId, token: &str) -> Result<Option<Guest>, storage::Error> {
        let hash = hash(token);
        self.db
            .read(move |conn| {
                Ok(conn
                    .query_row(
                        "SELECT id, name FROM drive_link_guests
                         WHERE token_hash = ?1 AND link_id = ?2",
                        (hash, link.as_uuid()),
                        |row| {
                            Ok(Guest {
                                id: row.get(0)?,
                                name: row.get(1)?,
                            })
                        },
                    )
                    .optional()?)
            })
            .await
    }

    async fn start(
        &self,
        id: UploadId,
        link: LinkId,
        guest: &Guest,
        folder: ItemId,
        name: String,
        size: u64,
    ) -> Result<(), storage::Error> {
        let guest_id = guest.id.clone();
        let sender = guest.name.clone();
        self.db
            .write(move |tx| {
                tx.execute(
                    concat!(
                        "INSERT INTO drive_sent (id, link_id, guest_id, sender, folder_id, name, \
                         size, state, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'sending', ",
                        sql_now!(),
                        ")"
                    ),
                    (
                        id.as_uuid(),
                        link.as_uuid(),
                        guest_id,
                        sender,
                        folder.as_uuid(),
                        name,
                        i64::try_from(size).unwrap_or(i64::MAX),
                    ),
                )?;
                Ok::<_, storage::Error>(())
            })
            .await
    }

    async fn select(
        &self,
        condition: &'static str,
        value: Vec<u8>,
    ) -> Result<Vec<SentFile>, storage::Error> {
        self.db
            .read(move |conn| {
                let sql = format!("SELECT {SENT_COLUMNS} FROM drive_sent WHERE {condition}");
                let rows = conn
                    .prepare(&sql)?
                    .query_map([value], sent_from_row)?
                    .collect::<rusqlite::Result<_>>()?;
                Ok(rows)
            })
            .await
    }

    pub async fn get(&self, id: UploadId) -> Result<Option<SentFile>, storage::Error> {
        Ok(self
            .select("id = ?1", id.as_uuid().as_bytes().to_vec())
            .await?
            .pop())
    }

    /// What a guest sent, oldest first.
    async fn of_guest(&self, guest: &Guest) -> Result<Vec<SentFile>, storage::Error> {
        self.select(
            "guest_id = ?1 AND state != 'sending' ORDER BY created_at, id",
            guest.id.clone(),
        )
        .await
    }

    /// What waits for review in `folder`, oldest first.
    pub async fn held_in(&self, folder: ItemId) -> Result<Vec<SentFile>, storage::Error> {
        self.select(
            "folder_id = ?1 AND state = 'held' ORDER BY created_at, id",
            folder.as_uuid().as_bytes().to_vec(),
        )
        .await
    }

    /// Everything sent through `link` that's still around.
    pub async fn of_link(&self, link: LinkId) -> Result<Vec<SentFile>, storage::Error> {
        self.select("link_id = ?1", link.as_uuid().as_bytes().to_vec())
            .await
    }

    /// Who sent the file `item` through a link, if someone did.
    pub async fn sender_of(&self, item: ItemId) -> Result<Option<String>, storage::Error> {
        Ok(self
            .select(
                "item_id = ?1 AND state = 'saved'",
                item.as_uuid().as_bytes().to_vec(),
            )
            .await?
            .pop()
            .map(|sent| sent.sender))
    }

    async fn set_held(&self, id: UploadId) -> Result<(), storage::Error> {
        self.db
            .write(move |tx| {
                tx.execute(
                    "UPDATE drive_sent SET state = 'held' WHERE id = ?1",
                    [id.as_uuid()],
                )?;
                Ok::<_, storage::Error>(())
            })
            .await
    }

    async fn set_saved(&self, id: UploadId, item: &Item) -> Result<(), storage::Error> {
        let item_id = item.id;
        let name = item.name.clone();
        let hash = match &item.kind {
            ItemKind::File { blob, .. } => Some(blob.hash.0.to_vec()),
            ItemKind::Folder => None,
        };
        self.db
            .write(move |tx| {
                tx.execute(
                    "UPDATE drive_sent SET state = 'saved', item_id = ?2, hash = ?3, name = ?4
                     WHERE id = ?1",
                    (id.as_uuid(), item_id.as_uuid(), hash, name),
                )?;
                Ok::<_, storage::Error>(())
            })
            .await
    }

    async fn remove(&self, id: UploadId) -> Result<(), storage::Error> {
        self.db
            .write(move |tx| {
                tx.execute("DELETE FROM drive_sent WHERE id = ?1", [id.as_uuid()])?;
                Ok::<_, storage::Error>(())
            })
            .await
    }

    /// How many bytes sent through `link` are still kept: arriving, held,
    /// or saved and not deleted since.
    pub async fn kept(&self, storage: &Storage, link: LinkId) -> Result<u64, storage::Error> {
        let mut total = 0;
        for sent in self.of_link(link).await? {
            let counts = match (sent.state, sent.item) {
                (SentState::Saved, Some(item)) => storage.item(item).await?.is_some(),
                (SentState::Saved, None) => false,
                _ => true,
            };
            if counts {
                total += sent.size;
            }
        }
        Ok(total)
    }

    /// Forgets uploads that stopped arriving, which core removed after a
    /// day, and cancels held files whose folder is gone.
    pub async fn tidy(&self, storage: &Storage) -> Result<(), storage::Error> {
        let waiting: Vec<SentFile> = self
            .db
            .read(|conn| {
                let rows = conn
                    .prepare(&format!(
                        "SELECT {SENT_COLUMNS} FROM drive_sent WHERE state != 'saved'"
                    ))?
                    .query_map([], sent_from_row)?
                    .collect::<rusqlite::Result<_>>()?;
                Ok::<_, storage::Error>(rows)
            })
            .await?;
        for sent in waiting {
            let gone = match sent.state {
                SentState::Held => storage.item(sent.folder).await?.is_none(),
                _ => matches!(
                    storage.upload(sent.id).await,
                    Err(storage::Error::UploadNotFound)
                ),
            };
            if gone {
                match storage.cancel_upload(sent.id).await {
                    Ok(()) | Err(storage::Error::UploadNotFound) => {}
                    Err(err) => return Err(err),
                }
                self.remove(sent.id).await?;
            }
        }
        Ok(())
    }
}

fn random_token() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("the operating system's random number generator works");
    Base64UrlUnpadded::encode_string(&bytes)
}

fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// The way a guest's changes are recorded: nobody signed in.
fn visitor(storage: &Storage) -> Storage {
    storage.acting_as(Actor {
        user: None,
        via: Via::Web,
        address: None,
    })
}

/// `name` with a number before its extension, such as `Photo (2).jpg`.
fn numbered(name: &str, number: u32) -> String {
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension))
            if !stem.is_empty()
                && (1..=12).contains(&extension.chars().count())
                && extension.chars().all(char::is_alphanumeric) =>
        {
            (stem, Some(extension))
        }
        _ => (name, None),
    };
    match extension {
        Some(extension) => format!("{stem} ({number}).{extension}"),
        None => format!("{stem} ({number})"),
    }
}

/// Saves a sent file in `folder` under `name`, or with a number if the
/// name's taken, so it never replaces a file.
async fn save(storage: &Storage, sent: &SentFile, folder: ItemId) -> Result<Item, storage::Error> {
    let from = Sent {
        link: sent.link,
        sender: sent.sender.clone(),
    };
    let storage = visitor(storage);
    let mut name = sent.name.clone();
    for number in 2..=1000 {
        match storage
            .finish_sent_upload(sent.id, folder, &name, &from)
            .await
        {
            Err(storage::Error::NameTaken { .. }) => name = numbered(&sent.name, number),
            saved => return saved,
        }
    }
    Err(storage::Error::NameTaken { folder: false })
}

/// The guest's token in a request.
fn guest_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            (name == GUEST_COOKIE).then_some(value)
        })
}

impl LinkPages {
    /// The guest this browser is for the link, if it gave a name.
    pub(crate) async fn guest(&self, link: &Link, headers: &HeaderMap) -> Option<Guest> {
        let token = guest_token(headers)?;
        self.drive.drops.guest(link.id, token).await.ok().flatten()
    }
}

/// Text for a guest's script.
fn refused(status: StatusCode, message: &str) -> ApiError {
    ApiError::new(status, message)
}

fn link_closed() -> ApiError {
    refused(
        StatusCode::NOT_FOUND,
        "This link doesn't take files now. Ask whoever sent it to you for a new one.",
    )
}

/// The link and guest a write from the link pages' script is for, and the
/// folder it's about, which must be one the link can send to.
async fn sending(
    state: &LinkPages,
    token: &str,
    folder: Option<ItemId>,
    headers: &HeaderMap,
) -> Result<(Reached, Guest), ApiError> {
    if !headers.contains_key(SCRIPT_HEADER) {
        return Err(refused(
            StatusCode::BAD_REQUEST,
            "Send files from the link's page.",
        ));
    }
    let reached = state
        .reach(token, folder, headers)
        .await
        .map_err(|_| link_closed())?;
    let link = &reached.opened.link;
    let into_root = reached.path.len() == 1;
    if !link.kind.uploads() || (!link.kind.views() && !into_root) {
        return Err(link_closed());
    }
    if !matches!(reached.item().kind, ItemKind::Folder) {
        return Err(link_closed());
    }
    // The link sends as its maker, who must still be able to add files.
    let maker = state
        .drive
        .storage
        .access(link.made_by, reached.item().id)
        .await
        .ok()
        .flatten();
    if maker < Some(Access::Editor) {
        return Err(link_closed());
    }
    let guest = state.guest(link, headers).await.ok_or_else(|| {
        refused(
            StatusCode::FORBIDDEN,
            "Give your name first, then send your files.",
        )
    })?;
    Ok((reached, guest))
}

#[derive(Deserialize)]
pub(crate) struct GuestForm {
    name: String,
    /// The folder page to go back to, for a link that views too.
    folder: Option<ItemId>,
}

/// `POST /s/{token}/guest`: the name a visitor sends files as. It starts a
/// guest session in this browser.
pub(crate) async fn give_name(
    State(state): State<LinkPages>,
    Path(token): Path<String>,
    headers: HeaderMap,
    Form(form): Form<GuestForm>,
) -> Response {
    let Ok(reached) = state.reach(&token, form.folder, &headers).await else {
        return crate::link_pages::not_working();
    };
    let link = &reached.opened.link;
    if !link.kind.uploads() {
        return crate::link_pages::not_working();
    }
    let back = match form.folder {
        Some(folder) if reached.path.len() > 1 => format!("/s/{token}/i/{folder}#send"),
        _ => format!("/s/{token}#send"),
    };
    let name: String = form
        .name
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_owned();
    if name.is_empty() || name.chars().count() > MAX_GUEST_NAME {
        return see_other(&back);
    }
    let secret = match state.drive.drops.add_guest(link.id, name).await {
        Ok(secret) => secret,
        Err(err) => {
            tracing::warn!(%err, "couldn't start a guest session");
            return crate::link_pages::not_working();
        }
    };
    let mut response = see_other(&back);
    let cookie = format!(
        "{GUEST_COOKIE}={secret}; Path=/s/{token}; Max-Age={GUEST_FOR_SECS}; HttpOnly; Secure; \
         SameSite=Lax"
    );
    if let Ok(cookie) = HeaderValue::try_from(cookie) {
        response.headers_mut().append(SET_COOKIE, cookie);
    }
    response
}

#[derive(Deserialize)]
pub(crate) struct LeaveForm {
    folder: Option<ItemId>,
}

/// `POST /s/{token}/guest/leave`: forgets the guest in this browser, so
/// someone else can give their name.
pub(crate) async fn leave(Path(token): Path<String>, Form(form): Form<LeaveForm>) -> Response {
    let back = match form.folder {
        Some(folder) => format!("/s/{token}/i/{folder}#send"),
        None => format!("/s/{token}#send"),
    };
    let mut response = see_other(&back);
    let cookie =
        format!("{GUEST_COOKIE}=; Path=/s/{token}; Max-Age=0; HttpOnly; Secure; SameSite=Lax");
    if let Ok(cookie) = HeaderValue::try_from(cookie) {
        response.headers_mut().append(SET_COOKIE, cookie);
    }
    response
}

#[derive(Deserialize)]
pub(crate) struct NewSend {
    name: String,
    size: u64,
    /// The folder, for a link that views too. The link's own folder if
    /// left out.
    folder: Option<ItemId>,
}

#[derive(Serialize)]
pub(crate) struct SendingView {
    id: UploadId,
    size: u64,
    received: u64,
}

/// What a guest sees of a file they sent.
#[derive(Serialize)]
pub(crate) struct SentView {
    id: UploadId,
    name: String,
    size: u64,
    state: SentState,
    /// Whether they can still take it back.
    removable: bool,
}

/// `POST /s/{token}/uploads`: starts sending a file, if it fits.
pub(crate) async fn start(
    State(state): State<LinkPages>,
    Path(token): Path<String>,
    headers: HeaderMap,
    Json(request): Json<NewSend>,
) -> Result<(StatusCode, Json<SendingView>), ApiError> {
    let (reached, guest) = sending(&state, &token, request.folder, &headers).await?;
    let link = reached.opened.link.clone();
    let folder = reached.item().clone();
    let name = request.name.trim().to_owned();
    if name.is_empty() || name.contains('/') || name.len() > 255 {
        return Err(refused(
            StatusCode::BAD_REQUEST,
            "That file's name can't be used. Rename it, then send it again.",
        ));
    }
    let drive = &state.drive;
    if let Some(limit) = link.size_limit {
        let kept = drive.drops.kept(&drive.storage, link.id).await?;
        if kept.saturating_add(request.size) > limit {
            let left = limit.saturating_sub(kept);
            return Err(refused(
                StatusCode::PAYLOAD_TOO_LARGE,
                &format!(
                    "This link can't take that much. It has room for {} more.",
                    size(left)
                ),
            ));
        }
    }
    let upload = match drive
        .storage
        .start_upload_by(folder.owner, link.made_by, request.size)
        .await
    {
        Ok(upload) => upload,
        Err(storage::Error::QuotaFull) => {
            let owner = state.owner_name(&folder).await;
            return Err(refused(
                StatusCode::INSUFFICIENT_STORAGE,
                &format!("There's no room for this file. Ask {owner} to free some up."),
            ));
        }
        Err(err) => return Err(err.into()),
    };
    drive
        .drops
        .start(upload.id, link.id, &guest, folder.id, name, request.size)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(SendingView {
            id: upload.id,
            size: upload.size,
            received: 0,
        }),
    ))
}

/// One of this guest's files still arriving, through this link.
async fn own_sending(
    state: &LinkPages,
    token: &str,
    id: UploadId,
    headers: &HeaderMap,
) -> Result<(Reached, SentFile), ApiError> {
    let sent = state
        .drive
        .drops
        .get(id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    let (reached, guest) = sending(state, token, Some(sent.folder), headers).await?;
    if sent.link != reached.opened.link.id || sent.guest.as_ref() != Some(&guest.id) {
        return Err(ApiError::not_found());
    }
    Ok((reached, sent))
}

/// `GET /s/{token}/uploads/{id}`: how much of a file has arrived, so the
/// script picks up after a dropped connection.
pub(crate) async fn progress(
    State(state): State<LinkPages>,
    Path((token, id)): Path<(String, UploadId)>,
    headers: HeaderMap,
) -> Result<Json<SendingView>, ApiError> {
    let (_, sent) = own_sending(&state, &token, id, &headers).await?;
    let upload = state
        .drive
        .storage
        .upload(sent.id)
        .await
        .map_err(|_| ApiError::not_found())?;
    Ok(Json(SendingView {
        id: upload.id,
        size: upload.size,
        received: upload.received,
    }))
}

/// `PATCH /s/{token}/uploads/{id}`: the next piece of a file, which starts
/// where the `Upload-Offset` header says.
pub(crate) async fn append(
    State(state): State<LinkPages>,
    Path((token, id)): Path<(String, UploadId)>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<SendingView>, ApiError> {
    let (_, sent) = own_sending(&state, &token, id, &headers).await?;
    if sent.state != SentState::Sending {
        return Err(ApiError::not_found());
    }
    let offset = headers
        .get(api::UPLOAD_OFFSET)
        .and_then(|value| value.to_str().ok()?.parse().ok())
        .ok_or_else(|| refused(StatusCode::BAD_REQUEST, "Say where this piece starts."))?;
    let Some(_slot) = state.start_transfer(from.ip().to_canonical()) else {
        return Err(refused(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many files are on their way at once. Wait a moment, then try again.",
        ));
    };
    let upload = state
        .drive
        .storage
        .append(id, offset, api::reader(body))
        .await?;
    Ok(Json(SendingView {
        id: upload.id,
        size: upload.size,
        received: upload.received,
    }))
}

/// `POST /s/{token}/uploads/{id}/finish`: saves a file that has all
/// arrived in the folder, or holds it for review.
pub(crate) async fn finish(
    State(state): State<LinkPages>,
    Path((token, id)): Path<(String, UploadId)>,
    headers: HeaderMap,
) -> Result<Json<SentView>, ApiError> {
    let (reached, sent) = own_sending(&state, &token, id, &headers).await?;
    if sent.state != SentState::Sending {
        return Err(ApiError::not_found());
    }
    let drive = &state.drive;
    let link = &reached.opened.link;
    let (state_, name) = if link.review {
        drive.storage.hold_upload(id).await?;
        drive.drops.set_held(id).await?;
        drive.live.send(Hint::item(live::DRIVE_ITEMS, sent.folder));
        (SentState::Held, sent.name.clone())
    } else {
        let item = save(&drive.storage, &sent, sent.folder).await?;
        drive.drops.set_saved(id, &item).await?;
        (SentState::Saved, item.name)
    };
    let root = reached.root();
    if let Ok(true) = drive.links.uploaded(link.id).await {
        let event = NewEvent::about(Action::LinkUploaded, root.id, root.owner)
            .other(link.made_by)
            .details(serde_json::json!({
                "link": link.id,
                "sender": sent.sender,
                "review": link.review,
            }));
        if let Err(err) = drive.events.record(Actor::SERVER, event).await {
            tracing::warn!(%err, "couldn't record files sent through a link");
        }
    }
    Ok(Json(SentView {
        id,
        name,
        size: sent.size,
        state: state_,
        removable: true,
    }))
}

/// Whether the guest who sent `sent` can still take it back: while it
/// arrives or waits for review, or while the file in the folder is still
/// what they sent and still inside the link's folder.
async fn removable(state: &LinkPages, link: &Link, sent: &SentFile) -> bool {
    match (sent.state, sent.item, sent.hash) {
        (SentState::Sending | SentState::Held, _, _) => true,
        (SentState::Saved, Some(item), Some(hash)) => {
            let storage = &state.drive.storage;
            let unchanged = matches!(
                storage.item(item).await,
                Ok(Some(Item { kind: ItemKind::File { blob, .. }, trashed_at: None, .. }))
                    if blob.hash == hash
            );
            unchanged && matches!(storage.path_within(link.item, item).await, Ok(Some(_)))
        }
        _ => false,
    }
}

/// `DELETE /s/{token}/uploads/{id}`: takes back a file this guest sent,
/// for good, while they still can.
pub(crate) async fn take_back(
    State(state): State<LinkPages>,
    Path((token, id)): Path<(String, UploadId)>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    if !headers.contains_key(SCRIPT_HEADER) {
        return Err(ApiError::not_found());
    }
    let Ok(reached) = state.reach(&token, None, &headers).await else {
        return Err(link_closed());
    };
    let link = &reached.opened.link;
    let guest = state
        .guest(link, &headers)
        .await
        .ok_or_else(ApiError::not_found)?;
    let drive = &state.drive;
    let sent = drive
        .drops
        .get(id)
        .await?
        .filter(|sent| sent.link == link.id && sent.guest.as_ref() == Some(&guest.id))
        .ok_or_else(ApiError::not_found)?;
    if !removable(&state, link, &sent).await {
        return Err(refused(
            StatusCode::CONFLICT,
            "This file was changed or moved since you sent it, so you can't delete it now.",
        ));
    }
    match (sent.state, sent.item, sent.hash) {
        (SentState::Saved, Some(item), Some(hash)) => {
            match visitor(&drive.storage).take_back(item, hash).await {
                Ok(()) | Err(storage::Error::NotFound) => {}
                Err(storage::Error::Changed) => {
                    return Err(refused(
                        StatusCode::CONFLICT,
                        "This file was changed since you sent it, so you can't delete it now.",
                    ));
                }
                Err(err) => return Err(err.into()),
            }
        }
        _ => {
            match drive.storage.cancel_upload(id).await {
                Ok(()) | Err(storage::Error::UploadNotFound) => {}
                Err(err) => return Err(err.into()),
            }
            if sent.state == SentState::Held {
                drive.live.send(Hint::item(live::DRIVE_ITEMS, sent.folder));
            }
        }
    }
    drive.drops.remove(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The part of a link's page for sending files: the name form, or the drop
/// area and what this guest sent.
pub(crate) async fn section(
    state: &LinkPages,
    token: &str,
    reached: &Reached,
    headers: &HeaderMap,
) -> String {
    let link = &reached.opened.link;
    let folder = reached.item();
    let in_sub = reached.path.len() > 1;
    let folder_field = if in_sub {
        format!(
            "<input type=\"hidden\" name=\"folder\" value=\"{}\">",
            folder.id
        )
    } else {
        String::new()
    };
    let owner = escape(&state.owner_name(reached.root()).await);
    let mut html =
        String::from("<section class=\"send\" id=\"send\" aria-labelledby=\"send-title\">");
    let title = if link.kind.views() {
        "<h2 id=\"send-title\">Send files</h2>"
    } else {
        "<h2 id=\"send-title\" class=\"visually-hidden\">Send files</h2>"
    };
    html.push_str(title);
    let Some(guest) = state.guest(link, headers).await else {
        let _ = write!(
            html,
            "<form method=\"post\" action=\"/s/{token}/guest\" class=\"guest\">{folder_field}\
             <label for=\"guest-name\">Your name</label>\
             <input id=\"guest-name\" name=\"name\" maxlength=\"{MAX_GUEST_NAME}\" \
             autocomplete=\"name\" required>\
             <p class=\"facts\">{owner} sees your name with the files you send.</p>\
             <button type=\"submit\">Continue</button></form></section>"
        );
        return html;
    };
    let mut facts = Vec::new();
    if link.review {
        facts.push(format!(
            "{owner} reviews files before they join the folder."
        ));
    }
    if let Some(limit) = link.size_limit {
        let kept = state
            .drive
            .drops
            .kept(&state.drive.storage, link.id)
            .await
            .unwrap_or(0);
        facts.push(format!(
            "There's room for {} more.",
            size(limit.saturating_sub(kept))
        ));
    }
    let _ = write!(
        html,
        "<form method=\"post\" action=\"/s/{token}/guest/leave\" class=\"as\">{folder_field}\
         <span>Sending as {name}.</span> <button type=\"submit\" class=\"plain\">Not {name}?\
         </button></form>",
        name = escape(&guest.name),
    );
    let folder_attr = if in_sub {
        format!(" data-folder=\"{}\"", folder.id)
    } else {
        String::new()
    };
    let _ = write!(
        html,
        "<div class=\"drop\" data-token=\"{token}\" data-piece=\"{PIECE_LEN}\"{folder_attr}>\
         <input id=\"files\" type=\"file\" multiple class=\"visually-hidden\">\
         <label for=\"files\" class=\"button\">Choose files</label>\
         <span class=\"or\">or drop them here</span></div>\
         <noscript><p class=\"error\">Turn on JavaScript in your browser to send files.</p>\
         </noscript>"
    );
    for fact in facts {
        let _ = write!(html, "<p class=\"facts\">{fact}</p>");
    }
    html.push_str("<p class=\"error\" role=\"alert\" id=\"send-error\" hidden></p>");
    let sent = state.drive.drops.of_guest(&guest).await.unwrap_or_default();
    html.push_str(
        "<h3 id=\"sent-title\">Your files</h3><ul class=\"sent\" id=\"sent\" \
         aria-labelledby=\"sent-title\">",
    );
    for file in &sent {
        let removable = removable(state, link, file).await;
        html.push_str(&sent_row(
            file.id, &file.name, file.size, file.state, removable,
        ));
    }
    html.push_str("</ul>");
    if sent.is_empty() {
        html.push_str("<p class=\"facts\" id=\"sent-none\">Files you send show here.</p>");
    }
    html.push_str("</section><script src=\"/links.js\"></script>");
    html
}

/// A row in a guest's list of files. The script makes the same rows.
fn sent_row(id: UploadId, name: &str, bytes: u64, state: SentState, removable: bool) -> String {
    let status = match state {
        SentState::Held => "Waiting for review",
        SentState::Saved => "Sent",
        SentState::Sending => "Sending",
    };
    let button = if removable {
        format!(
            "<button type=\"button\" class=\"plain\" data-remove=\"{id}\" \
             aria-label=\"Delete {name}\">Delete</button>",
            name = escape(name)
        )
    } else {
        String::new()
    };
    format!(
        "<li data-id=\"{id}\"><span class=\"name\">{}</span>\
         <span class=\"detail\">{}, {status}</span>{button}</li>",
        escape(name),
        size(bytes)
    )
}

// The routes on the main server, for people who review held files.

/// A held file, as reviewers see it.
#[derive(Serialize)]
pub(crate) struct HeldView {
    id: UploadId,
    name: String,
    size: u64,
    sender: String,
    created_at: String,
}

/// The held file `id`, if `user` can add files to its folder.
async fn reviewable(
    state: &DriveState,
    user: accordion_types::UserId,
    id: UploadId,
) -> Result<SentFile, ApiError> {
    let sent = state
        .drops
        .get(id)
        .await?
        .filter(|sent| sent.state == SentState::Held)
        .ok_or_else(ApiError::not_found)?;
    state.reach(user, sent.folder, Access::Editor).await?;
    Ok(sent)
}

/// `GET /items/{id}/held`: files sent through links that wait for review
/// in a folder, for people who can add files to it.
pub(crate) async fn held(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<ItemId>,
) -> Result<Json<Vec<HeldView>>, ApiError> {
    state.reach(me.user.id, id, Access::Editor).await?;
    let views = state
        .drops
        .held_in(id)
        .await?
        .into_iter()
        .map(|sent| HeldView {
            id: sent.id,
            name: sent.name,
            size: sent.size,
            sender: sent.sender,
            created_at: sent.created_at,
        })
        .collect();
    Ok(Json(views))
}

/// `GET /held/{id}/content`: a held file, to look at before accepting it.
/// It only downloads, as files from a link do.
pub(crate) async fn content(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<UploadId>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let sent = reviewable(&state, me.user.id, id).await?;
    let file = state.storage.read_upload(id).await?;
    api::send(
        &headers,
        file,
        sent.size,
        &format!("\"held-{id}\""),
        "application/octet-stream",
        api::disposition("attachment", &sent.name),
        "sandbox",
    )
    .await
}

/// `POST /held/{id}/accept`: saves a held file in its folder, numbered if
/// its name is taken.
pub(crate) async fn accept(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<UploadId>,
) -> Result<Json<ItemView>, ApiError> {
    let sent = reviewable(&state, me.user.id, id).await?;
    let (_, access) = state.reach(me.user.id, sent.folder, Access::Editor).await?;
    let item = save(&state.storage, &sent, sent.folder).await?;
    state.drops.set_saved(id, &item).await?;
    tracing::info!(user = %me.user.id, item = %item.id, "accepted a file sent through a link");
    Ok(Json(state.view(me.user.id, item, access).await?))
}

/// `DELETE /held/{id}`: deletes a held file without saving it.
pub(crate) async fn refuse(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<UploadId>,
) -> Result<StatusCode, ApiError> {
    let sent = reviewable(&state, me.user.id, id).await?;
    match state.storage.cancel_upload(id).await {
        Ok(()) | Err(storage::Error::UploadNotFound) => {}
        Err(err) => return Err(err.into()),
    }
    state.drops.remove(id).await?;
    state.live.send(Hint::item(live::DRIVE_ITEMS, sent.folder));
    tracing::info!(user = %me.user.id, "deleted a file sent through a link");
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_go_before_the_extension() {
        assert_eq!(numbered("Photo.jpg", 2), "Photo (2).jpg");
        assert_eq!(numbered("notes", 3), "notes (3)");
        assert_eq!(numbered(".bashrc", 2), ".bashrc (2)");
        assert_eq!(numbered("Budget v1.2 final", 2), "Budget v1.2 final (2)");
        assert_eq!(numbered("archive.tar.gz", 2), "archive.tar (2).gz");
    }
}
