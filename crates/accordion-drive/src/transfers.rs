//! Transferring ownership and requesting access in `/api/drive` (decision
//! 35). Core keeps the offers and requests and decides who may do what.
//!
//! Asking for access answers the same whether the item exists or not, so a
//! link never shows that something exists.

use accordion_core::storage::{AccessRequest, Offer};
use accordion_module::{ApiError, Authenticated};
use accordion_types::{ItemId, UserId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};

use crate::DriveState;
use crate::api::ItemView;
use accordion_core::storage::Access;

/// Someone, by name.
#[derive(Serialize)]
pub(crate) struct PersonView {
    id: UserId,
    username: String,
    display_name: String,
}

/// An offer of an item.
#[derive(Serialize)]
pub(crate) struct OfferView {
    item: ItemId,
    from: PersonView,
    to: PersonView,
    /// The space it would take in the new owner's storage.
    size: u64,
    created_at: String,
}

/// An offer waiting for the signed-in person, with the item.
#[derive(Serialize)]
pub(crate) struct WaitingView {
    #[serde(flatten)]
    offer: OfferView,
    item_view: ItemView,
}

/// A request for access, with who asked.
#[derive(Serialize)]
pub(crate) struct RequestView {
    user: PersonView,
    message: Option<String>,
    created_at: String,
}

impl DriveState {
    /// Someone by name, or `None` for an account being deleted.
    async fn person_view(&self, id: UserId) -> Result<Option<PersonView>, ApiError> {
        Ok(self.identity.user(id).await?.map(|user| PersonView {
            id: user.id,
            username: user.username,
            display_name: user.display_name,
        }))
    }

    async fn offer_view(&self, offer: Offer) -> Result<Option<OfferView>, ApiError> {
        let (Some(from), Some(to)) = (
            self.person_view(offer.from).await?,
            self.person_view(offer.to).await?,
        ) else {
            return Ok(None);
        };
        Ok(Some(OfferView {
            item: offer.item,
            from,
            to,
            size: offer.size,
            created_at: offer.created_at,
        }))
    }

    async fn request_view(&self, request: AccessRequest) -> Result<Option<RequestView>, ApiError> {
        Ok(self
            .person_view(request.user)
            .await?
            .map(|user| RequestView {
                user,
                message: request.message,
                created_at: request.created_at,
            }))
    }
}

/// `GET /items/{id}/transfer`: the offer waiting for an item, for its owner
/// and the person it's offered to, or `null`.
pub(crate) async fn offer(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<ItemId>,
) -> Result<Json<Option<OfferView>>, ApiError> {
    state.reach(me.user.id, id, Access::Viewer).await?;
    let view = match state.storage.ownership_offer(id, me.user.id).await? {
        Some(offer) => state.offer_view(offer).await?,
        None => None,
    };
    Ok(Json(view))
}

#[derive(Deserialize)]
pub(crate) struct NewOffer {
    to: UserId,
}

/// `PUT /items/{id}/transfer`: offers an item to someone it's shared with,
/// replacing any earlier offer. Only its owner may.
pub(crate) async fn make_offer(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<ItemId>,
    Json(request): Json<NewOffer>,
) -> Result<Json<OfferView>, ApiError> {
    state.reach(me.user.id, id, Access::Owner).await?;
    let offer = state
        .by(&me)
        .offer_ownership(id, request.to, me.user.id)
        .await?;
    tracing::info!(user = %me.user.id, item = %id, to = %request.to, "offered an item to someone");
    let view = state
        .offer_view(offer)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(view))
}

/// `DELETE /items/{id}/transfer`: takes back the offer of an item.
pub(crate) async fn cancel(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<ItemId>,
) -> Result<StatusCode, ApiError> {
    state.reach(me.user.id, id, Access::Owner).await?;
    state.storage.cancel_ownership_offer(id, me.user.id).await?;
    tracing::info!(user = %me.user.id, item = %id, "canceled an offer of an item");
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /items/{id}/transfer/accept`: accepts the offer of an item, which
/// makes it the signed-in person's, at the top of the same place in their
/// storage. Answers with the item as it is now.
pub(crate) async fn accept(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<ItemId>,
) -> Result<Json<ItemView>, ApiError> {
    state.reach(me.user.id, id, Access::Viewer).await?;
    let item = state.by(&me).accept_ownership(id, me.user.id).await?;
    tracing::info!(user = %me.user.id, item = %id, "accepted an item");
    Ok(Json(state.view(me.user.id, item, Access::Owner).await?))
}

/// `POST /items/{id}/transfer/decline`: turns down the offer of an item,
/// which tells its owner.
pub(crate) async fn decline(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<ItemId>,
) -> Result<StatusCode, ApiError> {
    state.reach(me.user.id, id, Access::Viewer).await?;
    state.by(&me).decline_ownership(id, me.user.id).await?;
    tracing::info!(user = %me.user.id, item = %id, "declined an item");
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /transfers`: the offers waiting for the signed-in person, newest
/// first, each with its item.
pub(crate) async fn waiting(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
) -> Result<Json<Vec<WaitingView>>, ApiError> {
    let mut views = Vec::new();
    for offer in state.storage.ownership_offers(me.user.id).await? {
        let Some(item) = state.storage.item(offer.item).await? else {
            continue;
        };
        let Some(access) = state.storage.access(me.user.id, offer.item).await? else {
            continue;
        };
        let item_view = state.view(me.user.id, item, access).await?;
        if let Some(offer) = state.offer_view(offer).await? {
            views.push(WaitingView { offer, item_view });
        }
    }
    Ok(Json(views))
}

#[derive(Deserialize)]
pub(crate) struct NewRequest {
    #[serde(default)]
    message: Option<String>,
}

/// `POST /items/{id}/access-requests`: asks the owner and managers of an
/// item for access. It answers 202 whether or not the item exists, or the
/// person can already open it, so it never shows what exists.
pub(crate) async fn request_access(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<ItemId>,
    Json(request): Json<NewRequest>,
) -> Result<StatusCode, ApiError> {
    state
        .by(&me)
        .request_access(id, me.user.id, request.message.as_deref())
        .await?;
    tracing::info!(user = %me.user.id, item = %id, "asked for access");
    Ok(StatusCode::ACCEPTED)
}

/// `GET /items/{id}/access-requests`: the requests for access waiting for
/// an answer, oldest first, for its owner and managers. To answer one,
/// share the item with the person, or decline it.
pub(crate) async fn requests(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path(id): Path<ItemId>,
) -> Result<Json<Vec<RequestView>>, ApiError> {
    state.reach(me.user.id, id, Access::Manager).await?;
    let mut views = Vec::new();
    for request in state.storage.access_requests(id, me.user.id).await? {
        views.extend(state.request_view(request).await?);
    }
    Ok(Json(views))
}

/// `DELETE /items/{id}/access-requests/{user}`: turns down someone's
/// request for access, which tells nobody.
pub(crate) async fn decline_request(
    State(state): State<DriveState>,
    Authenticated(me): Authenticated,
    Path((id, user)): Path<(ItemId, UserId)>,
) -> Result<StatusCode, ApiError> {
    state.reach(me.user.id, id, Access::Manager).await?;
    state
        .storage
        .decline_access_request(id, user, me.user.id)
        .await?;
    tracing::info!(user = %me.user.id, item = %id, from = %user, "declined a request for access");
    Ok(StatusCode::NO_CONTENT)
}
