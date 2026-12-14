//! Accordion Drive: people's files and folders, through a JSON API for
//! Accordion's apps and WebDAV for standard clients, such as File Explorer
//! on Windows and Finder on a Mac.
//!
//! Drive keeps no files of its own. Core's storage service holds them
//! (decision 6 in the `accordion` repo's `docs/decisions`), and Drive is how
//! people reach them. People see their own files and what others shared
//! with them, and core decides what each person may do (decision 16).

mod activity;
mod api;
mod archive;
mod colors;
mod dav;
mod descriptions;
mod drops;
mod importer;
mod link_pages;
mod links;
mod places;
mod settings;
mod sharing;
mod shortcuts;
mod stars;
mod sync;
pub mod takeout;
mod time;
mod transfers;

use std::sync::Arc;

use accordion_core::db::Migration;
use accordion_core::events::Events;
use accordion_core::identity::{Identity, SignedIn};
use accordion_core::storage::{Access, Item, Storage};
use accordion_core::takeout::Product;
use accordion_core::texts::Texts;
use accordion_core::thumbnails::Thumbnails;
use accordion_module::{
    ApiError, BoxFuture, Module, Routes, Services, StartError, Started, Stopping,
};
use accordion_types::{ItemId, UserId};
use axum::extract::FromRef;
use axum::http::StatusCode;

/// The name Drive's migrations are recorded under.
const OWNER: &str = "drive";

/// Drive's tables, in the order they were added. Each table's module has
/// its own.
static MIGRATIONS: &[Migration] = &[
    stars::MIGRATION,
    settings::MIGRATION,
    colors::MIGRATION,
    descriptions::MIGRATION,
    settings::CLICK_MIGRATION,
    links::MIGRATION,
    links::DROP_MIGRATION,
];

/// What Drive brings from Google Takeout (decision 34): Google Drive's
/// files. The server's program answers the sandbox's `takeout-read` with
/// these.
pub static TAKEOUT_PRODUCTS: [&dyn Product; 1] = [&takeout::GoogleDrive];

/// The Drive module. Add it to the server's list of modules.
pub struct Drive;

impl Module for Drive {
    fn id(&self) -> &'static str {
        "drive"
    }

    fn name(&self) -> &'static str {
        "Drive"
    }

    /// Everyone's files, with their earlier versions and the trash. What
    /// other modules keep beside them, such as mail, is theirs to count.
    fn data_size(&self, services: &Services) -> BoxFuture<Option<u64>> {
        let identity = services.identity.clone();
        let storage = services.storage.clone();
        Box::pin(async move {
            let mut total = 0;
            for member in identity.members().await.ok()? {
                total += storage.usage(member.user.id).await.ok()?.used;
                for (_, bytes) in storage.space_by_module(member.user.id).await.ok()? {
                    total -= bytes.min(total);
                }
            }
            Some(total)
        })
    }

    fn takeout_products(&self) -> &'static [&'static dyn Product] {
        &TAKEOUT_PRODUCTS
    }

    fn start(
        &self,
        services: Services,
        stopping: Stopping,
    ) -> BoxFuture<Result<Started, StartError>> {
        Box::pin(async move {
            services.db.migrate(OWNER, MIGRATIONS).await?;
            let state = DriveState {
                stars: stars::Stars::new(services.db.clone()),
                colors: colors::Colors::new(services.db.clone()),
                descriptions: descriptions::Descriptions::new(services.db.clone()),
                links: links::Links::new(services.db.clone()),
                drops: drops::Drops::new(services.db.clone()),
                live: services.live.clone(),
                link_origin: services.link_origin,
                settings: settings::Settings::new(services.db),
                identity: services.identity,
                dav: Arc::new(dav::handler(
                    services.storage.clone(),
                    dav::Address::MyDrive,
                )),
                shared_dav: Arc::new(dav::handler(services.storage.clone(), dav::Address::Shared)),
                places_dav: Arc::new(dav::handler(services.storage.clone(), dav::Address::Places)),
                storage: services.storage,
                thumbnails: services.thumbnails,
                texts: services.texts,
                events: services.events,
            };
            // Google Drive's files from Takeout, while Drive is on.
            let importing = services
                .takeout
                .add_importer(Arc::new(importer::DriveImporter {
                    stars: state.stars.clone(),
                    descriptions: state.descriptions.clone(),
                }));
            Ok(Started {
                routes: Routes {
                    api: Some(api::routes(state.clone())),
                    dav: Some(dav::routes(state.clone(), dav::Address::MyDrive)),
                    more_dav: vec![
                        (
                            dav::SHARED,
                            dav::routes(state.clone(), dav::Address::Shared),
                        ),
                        (
                            dav::PLACES,
                            dav::routes(state.clone(), dav::Address::Places),
                        ),
                    ],
                    pages: None,
                    links: Some(link_pages::routes(state.clone())),
                },
                background: Some(Box::pin(async move {
                    // Files sent through links that stopped arriving, or
                    // whose folder is gone, every hour.
                    let mut hourly = tokio::time::interval(std::time::Duration::from_secs(3600));
                    let stopped = stopping.wait();
                    tokio::pin!(stopped);
                    loop {
                        tokio::select! {
                            () = &mut stopped => break,
                            _ = hourly.tick() => {
                                if let Err(err) = state.drops.tidy(&state.storage).await {
                                    tracing::warn!(%err, "couldn't tidy files sent through links");
                                }
                            }
                        }
                    }
                    drop(importing);
                })),
            })
        })
    }
}

#[derive(Clone)]
struct DriveState {
    identity: Identity,
    stars: stars::Stars,
    colors: colors::Colors,
    descriptions: descriptions::Descriptions,
    settings: settings::Settings,
    links: links::Links,
    drops: drops::Drops,
    live: accordion_core::live::Live,
    /// Where link pages are, while link sharing is on.
    link_origin: tokio::sync::watch::Receiver<Option<String>>,
    storage: Storage,
    thumbnails: Thumbnails,
    texts: Texts,
    events: Events,
    dav: Arc<dav_server::DavHandler<dav::Credentials>>,
    /// For `/dav/shared`.
    shared_dav: Arc<dav_server::DavHandler<dav::Credentials>>,
    /// For `/dav/places`.
    places_dav: Arc<dav_server::DavHandler<dav::Credentials>>,
}

impl FromRef<DriveState> for Identity {
    fn from_ref(state: &DriveState) -> Self {
        state.identity.clone()
    }
}

impl DriveState {
    /// Storage acting as the signed-in person, so their changes are
    /// recorded as theirs.
    fn by(&self, me: &SignedIn) -> Storage {
        self.storage.acting_as(accordion_module::auth::actor(me))
    }

    /// An item that `user` may use at `needed` or above, with what they may
    /// do. What nobody shared with them is "not found", so nobody learns
    /// what other people have.
    async fn reach(
        &self,
        user: UserId,
        id: ItemId,
        needed: Access,
    ) -> Result<(Item, Access), ApiError> {
        let access = self
            .storage
            .access(user, id)
            .await?
            .ok_or_else(ApiError::not_found)?;
        if access < needed {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                match needed {
                    Access::Owner => "Only the owner can do that.",
                    Access::Manager => "Only the owner or a manager can do that.",
                    _ => "You can only view this. Ask its owner for edit access.",
                },
            ));
        }
        let item = self
            .storage
            .item(id)
            .await?
            .ok_or_else(ApiError::not_found)?;
        Ok((item, access))
    }
}
