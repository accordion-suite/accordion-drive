//! Shortcuts in My Drive in `/api/drive` (decision 35). Core keeps them
//! and decides where they may go. Only the person who made a shortcut sees
//! it, so every address here works on the signed-in person's own.

use accordion_core::storage::{self, Access, Shortcut};
use accordion_module::{ApiError, Authenticated};
use accordion_types::{ItemId, ShortcutId, UserId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::DriveState;
use crate::api::ItemView;

/// A shortcut, with the item it leads to.
#[derive(Serialize)]
pub(crate) struct ShortcutView {
    id: ShortcutId,
    /// The folder it's in.
    parent: ItemId,
    /// Its own name, the item's when it was made.
    name: String,
    /// The item it leads to.
    target: ItemId,
    /// Whether it leads to a folder.
    folder: bool,
    created_at: String,
    /// The item as the person sees it, or null once they can't open it,
    /// such as when it's unshared, in the trash, or deleted.
    item: Option<ItemView>,
}

/// Someone else's shortcut, or an item or folder the person can't open,
/// reads the same as one that doesn't exist.
fn hidden(err: storage::Error) -> ApiError {
    match err {
        storage::Error::NotFound | storage::Error::NoShortcut => ApiError::not_found(),
        err => err.into(),
    }
}

impl DriveState {
    async fn shortcut_views(
        &self,
        user: UserId,
        shortcuts: Vec<Shortcut>,
    ) -> Result<Vec<ShortcutView>, ApiError> {
        let owners: Vec<UserId> = shortcuts
            .iter()
            .filter_map(|shortcut| shortcut.item.as_ref().map(|(item, _)| item.owner))
            .collect();
        let reader = self.reader(user, owners).await?;
        let mut views: Vec<ShortcutView> = shortcuts
            .into_iter()
            .map(|shortcut| ShortcutView {
                id: shortcut.id,
                parent: shortcut.parent,
                name: shortcut.name,
                target: shortcut.target,
                folder: shortcut.folder,
                created_at: shortcut.created_at,
                item: shortcut
                    .item
                    .map(|(item, access)| ItemView::new(item, access, &reader, &self.thumbnails)),
            })
            .collect();
        self.size_folders(views.iter_mut().filter_map(|view| view.item.as_mut()))
            .await?;
        Ok(views)
    }

    async fn shortcut_view(
        &self,
        user: UserId,
        shortcut: Shortcut,
    ) -> Result<ShortcutView, ApiError> {
        let mut views = self.shortcut_views(user, vec![shortcut]).await?;
        Ok(views.pop().expect("one view for one shortcut"))
    }
}

/// `GET /items/{id}/shortcuts`: the signed-in person's shortcuts in a
/// folder, by name.
pub(crate) async fn list(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(folder): Path<ItemId>,
) -> Result<Json<Vec<ShortcutView>>, ApiError> {
    state.reach(me.user.id, folder, Access::Viewer).await?;
    let shortcuts = state.storage.shortcuts(me.user.id, folder).await?;
    Ok(Json(state.shortcut_views(me.user.id, shortcuts).await?))
}

#[derive(Deserialize)]
pub(crate) struct NewShortcut {
    /// The item it leads to.
    target: ItemId,
    /// My Drive, or one of the person's folders in it.
    folder: ItemId,
}

/// `POST /shortcuts`: adds a shortcut to an item the person can open, named
/// as the item is.
pub(crate) async fn add(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Json(request): Json<NewShortcut>,
) -> Result<(StatusCode, Json<ShortcutView>), ApiError> {
    let shortcut = state
        .storage
        .add_shortcut(me.user.id, request.target, request.folder)
        .await
        .map_err(hidden)?;
    Ok((
        StatusCode::CREATED,
        Json(state.shortcut_view(me.user.id, shortcut).await?),
    ))
}

/// What `PATCH /shortcuts/{id}` changes. Fields left out stay as they are.
#[derive(Deserialize)]
pub(crate) struct ShortcutChange {
    name: Option<String>,
    folder: Option<ItemId>,
}

/// `PATCH /shortcuts/{id}`: renames a shortcut, moves it, or both.
pub(crate) async fn change(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<ShortcutId>,
    Json(request): Json<ShortcutChange>,
) -> Result<Json<ShortcutView>, ApiError> {
    let user = me.user.id;
    let mut shortcut = state.storage.shortcut(user, id).await.map_err(hidden)?;
    if let Some(folder) = request.folder {
        shortcut = state
            .storage
            .move_shortcut(user, id, folder)
            .await
            .map_err(hidden)?;
    }
    if let Some(name) = request.name {
        shortcut = state
            .storage
            .rename_shortcut(user, id, &name)
            .await
            .map_err(hidden)?;
    }
    Ok(Json(state.shortcut_view(user, shortcut).await?))
}

/// `DELETE /shortcuts/{id}`: removes a shortcut. The item stays as it is.
pub(crate) async fn remove(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<ShortcutId>,
) -> Result<StatusCode, ApiError> {
    state
        .storage
        .remove_shortcut(me.user.id, id)
        .await
        .map_err(hidden)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /shortcuts/{id}/restore`: puts back a shortcut removed in the last
/// day, for **Undo**.
pub(crate) async fn restore(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<ShortcutId>,
) -> Result<Json<ShortcutView>, ApiError> {
    let shortcut = state
        .storage
        .restore_shortcut(me.user.id, id)
        .await
        .map_err(hidden)?;
    Ok(Json(state.shortcut_view(me.user.id, shortcut).await?))
}
