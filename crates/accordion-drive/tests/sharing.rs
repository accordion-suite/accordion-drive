//! Sharing through the JSON API, and the check that every address asks
//! core who may do what (decision 16).

mod common;

use std::collections::BTreeSet;

use axum::http::StatusCode;
use common::{Person, Reply, Server, start};
use serde_json::{Value, json};

/// The reply for something someone can't see, word for word, so a test can
/// tell it from other kinds of "not found", such as a missing thumbnail.
const HIDDEN: &str = "That doesn't exist, or you don't have access to it.";

fn hidden(reply: &Reply) -> bool {
    reply.status == StatusCode::NOT_FOUND
        && serde_json::from_slice::<Value>(&reply.body).is_ok_and(|json| json["error"] == HIDDEN)
}

/// Alex's files: a "Holiday" folder shared with Sam as an editor, Kim as a
/// viewer, Ray as a commenter, Max as a manager, and a group with Gil in it
/// as viewers, with a
/// photo that has two versions, and a deleted file. Lee has no access, and
/// "Private" is Alex's alone.
struct Fixture {
    top: String,
    holiday: String,
    private: String,
    photo: String,
    first_version: String,
    trashed: String,
    upload: String,
    kim: String,
    lee: String,
    /// The group with Gil in it.
    group: String,
    /// A link Alex made to the holiday folder.
    link: String,
    /// A folder Alex offered to Kim, made only for the cases that need it.
    gift: String,
    /// Alex's shortcut in My Drive to the holiday folder.
    shortcut: String,
    /// Alex's shortcut to the private folder, removed.
    removed_shortcut: String,
    /// A file drop to the holiday folder that holds files for review, by
    /// its path on the link pages, and a guest's cookie for it.
    drop: (String, String),
    /// A file sent through it, waiting for review.
    held: String,
}

fn id(reply: Reply) -> String {
    assert!(
        reply.status.is_success(),
        "{}: {}",
        reply.status,
        reply.text()
    );
    reply.json()["id"].as_str().unwrap().to_owned()
}

async fn put_file(server: &Server, person: &Person, folder: &str, name: &str, body: &str) -> Reply {
    server
        .send(
            "PUT",
            &format!("/api/drive/items/{folder}/children/{name}"),
            &[("authorization", &person.bearer)],
            body.to_owned(),
        )
        .await
}

async fn share(server: &Server, item: &str, with: &Person, level: &str) -> Reply {
    server
        .api(
            &server.alex,
            "PUT",
            &format!("/items/{item}/shares/{}", with.id),
            Some(json!({ "level": level })),
        )
        .await
}

/// A folder in Alex's My Drive shared with everyone in the holiday
/// fixture, as `files` shares it, and offered to Kim.
async fn gift(server: &Server, n: usize) -> String {
    let alex = &server.alex;
    let top = id(server.api(alex, "GET", "/top", None).await);
    let gift = id(server
        .api(
            alex,
            "POST",
            &format!("/items/{top}/children"),
            Some(json!({ "name": format!("Gift {n}") })),
        )
        .await);
    for (person, level) in [
        (&server.sam, "editor"),
        (&server.kim, "viewer"),
        (&server.ray, "commenter"),
        (&server.gil, "viewer"),
        (&server.max, "manager"),
    ] {
        assert_eq!(
            share(server, &gift, person, level).await.status,
            StatusCode::OK
        );
    }
    let offered = server
        .api(
            alex,
            "PUT",
            &format!("/items/{gift}/transfer"),
            Some(json!({ "to": server.kim.id })),
        )
        .await;
    assert_eq!(offered.status, StatusCode::OK, "{}", offered.text());
    gift
}

/// Sends a file through a file drop, and returns its ID.
async fn hold(server: &Server, (path, cookie): &(String, String)) -> String {
    let started = server
        .link(
            "POST",
            &format!("{path}/uploads"),
            &[
                ("cookie", cookie),
                ("x-accordion-guest", "1"),
                ("content-type", "application/json"),
            ],
            json!({ "name": "sent.jpg", "size": 2 }).to_string(),
        )
        .await;
    let upload = id(started);
    let piece = server
        .link(
            "PATCH",
            &format!("{path}/uploads/{upload}"),
            &[
                ("cookie", cookie),
                ("x-accordion-guest", "1"),
                ("upload-offset", "0"),
            ],
            "hi",
        )
        .await;
    assert_eq!(piece.status, StatusCode::OK, "{}", piece.text());
    let finished = server
        .link(
            "POST",
            &format!("{path}/uploads/{upload}/finish"),
            &[("cookie", cookie), ("x-accordion-guest", "1")],
            "",
        )
        .await;
    assert_eq!(finished.json()["state"], "held", "{}", finished.text());
    upload
}

/// Alex's files for one test, in folders named with `n` so that tests
/// sharing a server don't meet.
async fn files(server: &Server, n: usize) -> Fixture {
    let alex = &server.alex;
    let top = id(server.api(alex, "GET", "/top", None).await);
    let new_folder = |name: String| {
        let top = top.clone();
        async move {
            id(server
                .api(
                    &server.alex,
                    "POST",
                    &format!("/items/{top}/children"),
                    Some(json!({ "name": name })),
                )
                .await)
        }
    };
    let holiday = new_folder(format!("Holiday {n}")).await;
    let private = new_folder(format!("Private {n}")).await;
    put_file(server, alex, &holiday, "beach.jpg", "first").await;
    let photo = id(put_file(server, alex, &holiday, "beach.jpg", "second").await);
    let versions = server
        .api(alex, "GET", &format!("/items/{photo}/versions"), None)
        .await
        .json();
    let first_version = versions[1]["id"].as_str().unwrap().to_owned();
    let trashed = id(put_file(server, alex, &holiday, "old.txt", "old").await);
    assert!(
        server
            .api(alex, "DELETE", &format!("/items/{trashed}"), None)
            .await
            .status
            .is_success()
    );
    let upload = id(server
        .api(alex, "POST", "/uploads", Some(json!({ "size": 2 })))
        .await);
    for (person, level) in [
        (&server.sam, "editor"),
        (&server.kim, "viewer"),
        (&server.ray, "commenter"),
        (&server.max, "manager"),
    ] {
        assert_eq!(
            share(server, &holiday, person, level).await.status,
            StatusCode::OK
        );
    }
    let group = server
        .identity
        .make_group(&format!("Kids {n}"), &[server.gil.id])
        .await
        .unwrap()
        .id
        .to_string();
    let shared = server
        .api(
            alex,
            "PUT",
            &format!("/items/{holiday}/group-shares/{group}"),
            Some(json!({ "level": "viewer" })),
        )
        .await;
    assert_eq!(shared.status, StatusCode::OK, "{}", shared.text());
    let link = server
        .api(
            alex,
            "POST",
            &format!("/items/{holiday}/links"),
            Some(json!({ "expires": "1d" })),
        )
        .await
        .json()["link"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let shortcut = id(server
        .api(
            alex,
            "POST",
            "/shortcuts",
            Some(json!({ "target": holiday, "folder": top })),
        )
        .await);
    let removed_shortcut = id(server
        .api(
            alex,
            "POST",
            "/shortcuts",
            Some(json!({ "target": private, "folder": top })),
        )
        .await);
    let removed = server
        .api(
            alex,
            "DELETE",
            &format!("/shortcuts/{removed_shortcut}"),
            None,
        )
        .await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
    let made = server
        .api(
            alex,
            "POST",
            &format!("/items/{holiday}/links"),
            Some(json!({ "expires": "1d", "kind": "upload", "review": true })),
        )
        .await
        .json();
    let path = made["url"]
        .as_str()
        .unwrap()
        .split_once("/s/")
        .map(|(_, token)| format!("/s/{token}"))
        .unwrap();
    let named = server
        .link(
            "POST",
            &format!("{path}/guest"),
            &[("content-type", "application/x-www-form-urlencoded")],
            "name=Jo",
        )
        .await;
    assert!(
        named.headers.contains_key("set-cookie"),
        "{} {} {made}",
        named.status,
        named.text()
    );
    let cookie = named.headers["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let drop = (path, cookie);
    let held = hold(server, &drop).await;
    Fixture {
        drop,
        held,
        link,
        gift: String::new(),
        shortcut,
        removed_shortcut,
        kim: server.kim.id.to_string(),
        lee: server.lee.id.to_string(),
        group,
        top,
        holiday,
        private,
        photo,
        first_version,
        trashed,
        upload,
    }
}

/// Who may use an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Needs {
    Viewer,
    Editor,
    /// The owner and managers.
    Manager,
    /// The owner and managers, and hidden from everyone else.
    ManagerAlone,
    Owner,
    /// Only the owner, and hidden from everyone else, like what's in the
    /// trash.
    OwnerAlone,
    /// Everyone, each with their own: their settings, their trash, and so
    /// on.
    Own,
    /// Admins, which nobody here is.
    Admin,
    /// Only the person an item is offered to, here Kim. Others who can open
    /// it hear there's no offer, and others can't see it.
    Offered,
}

struct Case {
    method: &'static str,
    /// The address as `routes` writes it, to check that every address has a
    /// case.
    route: &'static str,
    needs: Needs,
    request: fn(&Fixture) -> (String, Option<Value>),
}

fn cases() -> Vec<Case> {
    use Needs::*;
    macro_rules! case {
        ($method:literal, $route:literal, $needs:expr, |$f:ident| $path:expr) => {
            case!($method, $route, $needs, |$f| $path, None)
        };
        ($method:literal, $route:literal, $needs:expr, |$f:ident| $path:expr, $body:expr) => {
            Case {
                method: $method,
                route: $route,
                needs: $needs,
                request: |#[allow(unused_variables)] $f: &Fixture| ($path, $body),
            }
        };
    }
    vec![
        case!("GET", "/top", Own, |f| "/top".into()),
        case!("GET", "/items/{id}", Viewer, |f| format!(
            "/items/{}",
            f.photo
        )),
        case!(
            "PATCH",
            "/items/{id}",
            Editor,
            |f| format!("/items/{}", f.photo),
            Some(json!({ "name": "renamed.jpg" }))
        ),
        case!("DELETE", "/items/{id}", Editor, |f| format!(
            "/items/{}",
            f.photo
        )),
        case!("GET", "/items/{id}/children", Viewer, |f| format!(
            "/items/{}/children",
            f.holiday
        )),
        case!(
            "POST",
            "/items/{id}/children",
            Editor,
            |f| format!("/items/{}/children", f.holiday),
            Some(json!({ "name": "New folder" }))
        ),
        case!("PUT", "/items/{id}/children/{name}", Editor, |f| format!(
            "/items/{}/children/new.txt",
            f.holiday
        )),
        case!("GET", "/items/{id}/content", Viewer, |f| format!(
            "/items/{}/content",
            f.photo
        )),
        // Access is checked before If-Match, so without one, anyone allowed
        // gets 428 rather than 403 or "not found".
        case!("PUT", "/items/{id}/content", Editor, |f| format!(
            "/items/{}/content",
            f.photo
        )),
        case!("GET", "/items/{id}/preview", Viewer, |f| format!(
            "/items/{}/preview",
            f.photo
        )),
        // Anyone who can watch a video can ask for it to be converted.
        case!("POST", "/items/{id}/convert", Viewer, |f| format!(
            "/items/{}/convert",
            f.photo
        )),
        case!("GET", "/items/{id}/thumbnail", Viewer, |f| format!(
            "/items/{}/thumbnail",
            f.photo
        )),
        case!("GET", "/items/{id}/facts", Viewer, |f| format!(
            "/items/{}/facts",
            f.photo
        )),
        // A photo with no words read from it answers "not found", but not
        // the hidden kind.
        case!("GET", "/items/{id}/words", Viewer, |f| format!(
            "/items/{}/words",
            f.photo
        )),
        case!("POST", "/items/{id}/restore", OwnerAlone, |f| format!(
            "/items/{}/restore",
            f.trashed
        )),
        case!("GET", "/items/{id}/preview/{name}", Viewer, |f| format!(
            "/items/{}/preview/beach.jpg",
            f.photo
        )),
        // A color is the reader's own, as a star is.
        case!(
            "PUT",
            "/items/{id}/color",
            Viewer,
            |f| format!("/items/{}/color", f.holiday),
            Some(json!({ "color": "blue" }))
        ),
        case!("DELETE", "/items/{id}/color", Viewer, |f| format!(
            "/items/{}/color",
            f.holiday
        )),
        case!("GET", "/items/{id}/description", Viewer, |f| format!(
            "/items/{}/description",
            f.photo
        )),
        case!(
            "PUT",
            "/items/{id}/description",
            Editor,
            |f| format!("/items/{}/description", f.photo),
            Some(json!({ "description": "The first day at the beach." }))
        ),
        case!("GET", "/largest", Own, |f| "/largest".into()),
        case!("PUT", "/items/{id}/star", Viewer, |f| format!(
            "/items/{}/star",
            f.photo
        )),
        case!("DELETE", "/items/{id}/star", Viewer, |f| format!(
            "/items/{}/star",
            f.photo
        )),
        case!(
            "POST",
            "/items/{id}/copy",
            Viewer,
            |f| format!("/items/{}/copy", f.photo),
            Some(json!({ "name": "Copy of beach.jpg" }))
        ),
        case!("GET", "/items/{id}/versions", Editor, |f| format!(
            "/items/{}/versions",
            f.photo
        )),
        case!(
            "GET",
            "/items/{id}/versions/{version}/content",
            Editor,
            |f| format!("/items/{}/versions/{}/content", f.photo, f.first_version)
        ),
        case!(
            "POST",
            "/items/{id}/versions/{version}/restore",
            Editor,
            |f| format!("/items/{}/versions/{}/restore", f.photo, f.first_version)
        ),
        case!(
            "PUT",
            "/items/{id}/versions/{version}/name",
            Editor,
            |f| format!("/items/{}/versions/{}/name", f.photo, f.first_version),
            Some(json!({ "name": "First" }))
        ),
        case!(
            "DELETE",
            "/items/{id}/versions/{version}/name",
            Editor,
            |f| format!("/items/{}/versions/{}/name", f.photo, f.first_version)
        ),
        case!("GET", "/items/{id}/shares", Manager, |f| format!(
            "/items/{}/shares",
            f.holiday
        )),
        case!(
            "PUT",
            "/items/{id}/shares/{user}",
            Manager,
            |f| format!("/items/{}/shares/{}", f.holiday, f.lee),
            Some(json!({ "level": "viewer" }))
        ),
        case!("DELETE", "/items/{id}/shares/{user}", Manager, |f| format!(
            "/items/{}/shares/{}",
            f.holiday, f.kim
        )),
        case!("DELETE", "/items/{id}/shares", Owner, |f| format!(
            "/items/{}/shares",
            f.holiday
        )),
        case!("GET", "/items/{id}/group-shares", Manager, |f| format!(
            "/items/{}/group-shares",
            f.holiday
        )),
        case!(
            "PUT",
            "/items/{id}/group-shares/{group}",
            Manager,
            |f| format!("/items/{}/group-shares/{}", f.holiday, f.group),
            Some(json!({ "level": "editor" }))
        ),
        case!(
            "DELETE",
            "/items/{id}/group-shares/{group}",
            Manager,
            |f| format!("/items/{}/group-shares/{}", f.holiday, f.group)
        ),
        case!("GET", "/items/{id}/links", Editor, |f| format!(
            "/items/{}/links",
            f.holiday
        )),
        case!(
            "POST",
            "/items/{id}/links",
            Editor,
            |f| format!("/items/{}/links", f.holiday),
            Some(json!({ "expires": "1d" }))
        ),
        case!("GET", "/links", Admin, |f| "/links".into()),
        case!("DELETE", "/links/{id}", ManagerAlone, |f| format!(
            "/links/{}",
            f.link
        )),
        case!("GET", "/items/{id}/activity", Viewer, |f| format!(
            "/items/{}/activity",
            f.photo
        )),
        case!("GET", "/notifications", Own, |f| "/notifications".into()),
        case!("DELETE", "/notifications", Own, |f| {
            "/notifications?up_to=0".into()
        }),
        case!(
            "POST",
            "/notifications/seen",
            Own,
            |f| "/notifications/seen".into(),
            Some(json!({ "up_to": 0 }))
        ),
        case!(
            "POST",
            "/notifications/read",
            Own,
            |f| "/notifications/read".into(),
            Some(json!({ "ids": [] }))
        ),
        case!(
            "POST",
            "/notifications/remove",
            Own,
            |f| "/notifications/remove".into(),
            Some(json!({ "ids": [] }))
        ),
        // The owner and whoever it's offered to see the offer; anyone else
        // who can open it sees none.
        case!("GET", "/items/{id}/transfer", Viewer, |f| format!(
            "/items/{}/transfer",
            f.holiday
        )),
        case!(
            "PUT",
            "/items/{id}/transfer",
            Owner,
            |f| format!("/items/{}/transfer", f.holiday),
            Some(json!({ "to": f.kim }))
        ),
        case!("DELETE", "/items/{id}/transfer", Owner, |f| format!(
            "/items/{}/transfer",
            f.holiday
        )),
        case!("POST", "/items/{id}/transfer/accept", Offered, |f| format!(
            "/items/{}/transfer/accept",
            f.gift
        )),
        case!(
            "POST",
            "/items/{id}/transfer/decline",
            Offered,
            |f| format!("/items/{}/transfer/decline", f.gift)
        ),
        case!("GET", "/transfers", Own, |f| "/transfers".into()),
        // Anyone signed in may ask, and hears the same whatever it is.
        case!(
            "POST",
            "/items/{id}/access-requests",
            Own,
            |f| format!("/items/{}/access-requests", f.private),
            Some(json!({ "message": "May I?" }))
        ),
        case!("GET", "/items/{id}/access-requests", Manager, |f| format!(
            "/items/{}/access-requests",
            f.holiday
        )),
        case!(
            "DELETE",
            "/items/{id}/access-requests/{user}",
            Manager,
            |f| format!("/items/{}/access-requests/{}", f.holiday, f.lee)
        ),
        // Shortcuts are only their maker's: here Alex's, in Alex's My Drive.
        case!("GET", "/items/{id}/shortcuts", Viewer, |f| format!(
            "/items/{}/shortcuts",
            f.holiday
        )),
        case!(
            "POST",
            "/shortcuts",
            OwnerAlone,
            |f| "/shortcuts".into(),
            Some(json!({ "target": f.holiday, "folder": f.top }))
        ),
        case!(
            "PATCH",
            "/shortcuts/{id}",
            OwnerAlone,
            |f| format!("/shortcuts/{}", f.shortcut),
            Some(json!({ "name": "Trip" }))
        ),
        case!("DELETE", "/shortcuts/{id}", OwnerAlone, |f| format!(
            "/shortcuts/{}",
            f.shortcut
        )),
        case!("POST", "/shortcuts/{id}/restore", OwnerAlone, |f| format!(
            "/shortcuts/{}/restore",
            f.removed_shortcut
        )),
        case!("GET", "/shared", Own, |f| "/shared".into()),
        case!("GET", "/shared-by-me", Own, |f| "/shared-by-me".into()),
        case!("GET", "/trash", Own, |f| "/trash".into()),
        case!("DELETE", "/trash", Own, |f| "/trash".into()),
        case!("DELETE", "/trash/{id}", OwnerAlone, |f| format!(
            "/trash/{}",
            f.trashed
        )),
        case!("GET", "/usage", Own, |f| "/usage".into()),
        case!("GET", "/usage/types", Own, |f| "/usage/types".into()),
        case!("GET", "/retention", Own, |f| "/retention".into()),
        case!("GET", "/recent", Own, |f| "/recent".into()),
        case!("GET", "/starred", Own, |f| "/starred".into()),
        case!("GET", "/search", Own, |f| "/search?q=beach".into()),
        case!("GET", "/zip", Viewer, |f| format!("/zip?ids={}", f.photo)),
        case!("GET", "/settings", Own, |f| "/settings".into()),
        // The same list for everyone who's signed in.
        case!("GET", "/types", Own, |f| "/types".into()),
        case!(
            "PUT",
            "/settings",
            Own,
            |f| "/settings".into(),
            Some(json!({ "start_page": "home", "thumbnails": true }))
        ),
        case!(
            "POST",
            "/uploads",
            Editor,
            |f| "/uploads".into(),
            Some(json!({ "size": 1, "parent": f.holiday }))
        ),
        // Uploads belong to whoever started them, here Alex.
        case!("GET", "/uploads/{id}", OwnerAlone, |f| format!(
            "/uploads/{}",
            f.upload
        )),
        case!("PATCH", "/uploads/{id}", OwnerAlone, |f| format!(
            "/uploads/{}",
            f.upload
        )),
        case!("DELETE", "/uploads/{id}", OwnerAlone, |f| format!(
            "/uploads/{}",
            f.upload
        )),
        case!(
            "POST",
            "/uploads/{id}/finish",
            OwnerAlone,
            |f| format!("/uploads/{}/finish", f.upload),
            Some(json!({ "parent": f.top, "name": "up.txt" }))
        ),
        case!("GET", "/sync/start", Own, |f| "/sync/start".into()),
        case!("GET", "/places", Own, |f| "/places".into()),
        // Each person's own My Drive, or their own place.
        case!("GET", "/places/{place}", Own, |f| "/places/drive".into()),
        case!(
            "POST",
            "/move-check",
            Editor,
            |f| "/move-check".into(),
            Some(json!({ "items": [f.photo], "into": f.holiday }))
        ),
        case!("GET", "/sync/folders/{id}", Viewer, |f| format!(
            "/sync/folders/{}",
            f.holiday
        )),
        // Each person's own list. Without a cursor, it's 410: start over.
        case!("GET", "/sync/changes", Own, |f| "/sync/changes".into()),
        // Files sent through a link wait for whoever can add files to
        // their folder.
        case!("GET", "/items/{id}/held", Editor, |f| format!(
            "/items/{}/held",
            f.holiday
        )),
        case!("GET", "/held/{id}/content", Editor, |f| format!(
            "/held/{}/content",
            f.held
        )),
        case!("POST", "/held/{id}/accept", Editor, |f| format!(
            "/held/{}/accept",
            f.held
        )),
        case!("DELETE", "/held/{id}", Editor, |f| format!(
            "/held/{}",
            f.held
        )),
    ]
}

/// Every method and address that `routes` in `src/api.rs` serves.
fn served() -> BTreeSet<(String, String)> {
    let source = include_str!("../src/api.rs");
    let mut served = BTreeSet::new();
    for call in source.split(".route(").skip(1) {
        let call = call.split(".with_state").next().unwrap();
        let path = call.split('"').nth(1).unwrap();
        for method in ["get", "post", "put", "patch", "delete"] {
            let handler = format!("{method}(");
            let starts = call.match_indices(&handler).any(|(at, _)| {
                at == 0
                    || !call.as_bytes()[at - 1].is_ascii_alphanumeric()
                        && call.as_bytes()[at - 1] != b'_'
            });
            if starts {
                served.insert((method.to_uppercase(), path.to_owned()));
            }
        }
    }
    served
}

#[test]
fn every_address_has_a_case() {
    let listed: BTreeSet<(String, String)> = cases()
        .iter()
        .map(|case| (case.method.to_owned(), case.route.to_owned()))
        .collect();
    let served = served();
    assert!(served.len() > 30, "found only {served:?}");
    let missing: Vec<_> = served.difference(&listed).collect();
    assert!(
        missing.is_empty(),
        "Add a case to `cases` for each new address, saying who may use it: {missing:?}"
    );
    let extra: Vec<_> = listed.difference(&served).collect();
    assert!(extra.is_empty(), "These cases name no address: {extra:?}");
}

#[tokio::test]
async fn every_address_checks_access() {
    let server = start().await;
    for (n, case) in cases().into_iter().enumerate() {
        let label = format!("{} {}", case.method, case.route);
        // Fresh files for each, so one person's change doesn't decide the
        // next one's answer. The owner goes last. Max, a manager, may change
        // what Sam may, so he gets files of his own.
        let mut f = files(&server, n).await;
        let mut theirs = files(&server, n + 10_000).await;
        if case.needs == Needs::Offered {
            f.gift = gift(&server, n).await;
            theirs.gift = gift(&server, n + 10_000).await;
        }
        let people = [
            ("lee", &server.lee, None),
            ("kim", &server.kim, Some(Needs::Viewer)),
            // Drive has no comments, so a commenter may do what a viewer
            // may.
            ("ray", &server.ray, Some(Needs::Viewer)),
            // A viewer through a group.
            ("gil", &server.gil, Some(Needs::Viewer)),
            ("sam", &server.sam, Some(Needs::Editor)),
            ("max", &server.max, Some(Needs::Manager)),
            ("alex", &server.alex, Some(Needs::OwnerAlone)),
        ];
        for (name, person, has) in people {
            // Reviewing a held file uses it up, so each person gets one.
            if case.route.starts_with("/held/") {
                f.held = hold(&server, &f.drop).await;
                theirs.held = hold(&server, &theirs.drop).await;
            }
            let (path, body) = (case.request)(if name == "max" { &theirs } else { &f });
            let reply = if case.method == "PATCH" && case.route == "/uploads/{id}" {
                server
                    .send(
                        "PATCH",
                        &format!("/api/drive{path}"),
                        &[("authorization", &person.bearer), ("upload-offset", "0")],
                        "hi",
                    )
                    .await
            } else {
                server.api(person, case.method, &path, body.clone()).await
            };
            if case.needs == Needs::Admin {
                assert_eq!(reply.status, StatusCode::FORBIDDEN, "{label} as {name}");
                continue;
            }
            let allowed = match (case.needs, has) {
                (Needs::Own, _) => true,
                (Needs::Offered, _) => name == "kim",
                (_, None) => false,
                (Needs::OwnerAlone, Some(has)) => has == Needs::OwnerAlone,
                (Needs::Owner, Some(has)) => has == Needs::OwnerAlone,
                (Needs::ManagerAlone, Some(has)) => has >= Needs::Manager,
                (needs, Some(has)) => has >= needs,
            };
            let status = reply.status;
            if allowed {
                assert!(
                    status != StatusCode::FORBIDDEN && !hidden(&reply),
                    "{label} as {name}: expected access, got {status}: {}",
                    reply.text()
                );
            } else if case.needs == Needs::Offered && has.is_some() {
                assert_eq!(
                    status,
                    StatusCode::NOT_FOUND,
                    "{label} as {name}: {}",
                    reply.text()
                );
            } else if has.is_none() || matches!(case.needs, Needs::OwnerAlone | Needs::ManagerAlone)
            {
                assert!(
                    hidden(&reply),
                    "{label} as {name}: expected \"not found\", got {status}: {}",
                    reply.text()
                );
            } else {
                assert_eq!(
                    status,
                    StatusCode::FORBIDDEN,
                    "{label} as {name}: {}",
                    reply.text()
                );
            }
        }
    }
}

#[tokio::test]
async fn shares_and_lists_whats_shared() {
    let s = &start().await;
    let f = files(s, 0).await;

    let shares = s
        .api(
            &s.alex,
            "GET",
            &format!("/items/{}/shares", f.holiday),
            None,
        )
        .await
        .json();
    let people: Vec<_> = shares
        .as_array()
        .unwrap()
        .iter()
        .map(|share| (share["username"].clone(), share["level"].clone()))
        .collect();
    assert_eq!(
        people,
        [
            (json!("sam"), json!("editor")),
            (json!("kim"), json!("viewer")),
            (json!("ray"), json!("commenter")),
            (json!("max"), json!("manager"))
        ]
    );
    let rays = s.api(&s.ray, "GET", "/shared", None).await.json();
    assert_eq!(rays[0]["access"], "commenter");

    // Alex sees which of their items are shared.
    let mine = s
        .api(&s.alex, "GET", &format!("/items/{}/children", f.top), None)
        .await
        .json();
    let holiday = mine
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "Holiday 0")
        .unwrap();
    assert_eq!(holiday["shared"], true);
    assert_eq!(holiday["access"], "owner");
    assert_eq!(holiday["owner"], Value::Null);

    // Kim sees it in Shared with me, with Alex as the owner.
    let shared = s.api(&s.kim, "GET", "/shared", None).await.json();
    assert_eq!(shared.as_array().unwrap().len(), 1);
    assert_eq!(shared[0]["name"], "Holiday 0");
    assert_eq!(shared[0]["access"], "viewer");
    assert_eq!(shared[0]["owner"], "alex");
    assert_eq!(shared[0]["shared"], false);
    assert_eq!(shared[0]["folders"], json!([]));
    let inside = s
        .api(
            &s.kim,
            "GET",
            &format!("/items/{}/children", f.holiday),
            None,
        )
        .await
        .json();
    assert_eq!(inside[0]["name"], "beach.jpg");
    assert_eq!(inside[0]["access"], "viewer");
    // A share on the photo itself gives Kim more there.
    assert_eq!(
        share(s, &f.photo, &s.kim, "editor").await.status,
        StatusCode::OK
    );
    let inside = s
        .api(
            &s.kim,
            "GET",
            &format!("/items/{}/children", f.holiday),
            None,
        )
        .await
        .json();
    assert_eq!(inside[0]["access"], "editor");

    // Search and Recent include it, starting from the shared folder.
    let found = s.api(&s.kim, "GET", "/search?q=beach", None).await.json();
    assert_eq!(found[0]["folders"], json!(["Holiday 0"]));
    assert_eq!(found[0]["owner"], "alex");
    let recent = s.api(&s.sam, "GET", "/recent", None).await.json();
    assert_eq!(recent[0]["name"], "beach.jpg");
    assert_eq!(recent[0]["access"], "editor");

    // Starred keeps only what Kim can still reach.
    s.api(&s.kim, "PUT", &format!("/items/{}/star", f.photo), None)
        .await;
    assert_eq!(
        s.api(&s.kim, "GET", "/starred", None).await.json()[0]["name"],
        "beach.jpg"
    );
    for item in [&f.photo, &f.holiday] {
        let reply = s
            .api(
                &s.alex,
                "DELETE",
                &format!("/items/{item}/shares/{}", s.kim.id),
                None,
            )
            .await;
        assert_eq!(reply.status, StatusCode::NO_CONTENT);
    }
    assert_eq!(
        s.api(&s.kim, "GET", "/starred", None).await.json(),
        json!([])
    );
    assert_eq!(
        s.api(&s.kim, "GET", "/shared", None).await.json(),
        json!([])
    );

    // Alex's Shared by me lists the folder, with Sam still on it.
    let out = s.api(&s.alex, "GET", "/shared-by-me", None).await.json();
    assert_eq!(out.as_array().unwrap().len(), 1);
    assert_eq!(out[0]["name"], "Holiday 0");
    assert_eq!(out[0]["folders"], json!([]));
    assert_eq!(out[0]["shared"], true);
    assert_eq!(out[0]["shared_with"][0]["username"], "sam");
    assert_eq!(out[0]["shared_with"][0]["level"], "editor");
    assert!(out[0]["shared_at"].is_string());
    assert_eq!(
        s.api(&s.kim, "GET", "/shared-by-me", None).await.json(),
        json!([])
    );
    // Stop sharing removes everyone at once.
    let reply = s
        .api(
            &s.alex,
            "DELETE",
            &format!("/items/{}/shares", f.holiday),
            None,
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_eq!(
        s.api(&s.alex, "GET", "/shared-by-me", None).await.json(),
        json!([])
    );
    assert_eq!(
        s.api(&s.sam, "GET", "/shared", None).await.json(),
        json!([])
    );
    let reply = s
        .api(&s.kim, "GET", &format!("/items/{}", f.photo), None)
        .await;
    assert!(hidden(&reply));
}

#[tokio::test]
async fn shares_with_a_group() {
    let s = &start().await;
    let f = files(s, 0).await;

    // Alex sees the group, its members, and its level.
    let groups = s
        .api(
            &s.alex,
            "GET",
            &format!("/items/{}/group-shares", f.holiday),
            None,
        )
        .await
        .json();
    assert_eq!(groups.as_array().unwrap().len(), 1);
    assert_eq!(groups[0]["group"], f.group.as_str());
    assert_eq!(groups[0]["name"], "Kids 0");
    assert_eq!(groups[0]["everyone"], false);
    assert_eq!(groups[0]["members"], json!([s.gil.id]));
    assert_eq!(groups[0]["level"], "viewer");

    // Gil's Shared with me names the group.
    let shared = s.api(&s.gil, "GET", "/shared", None).await.json();
    assert_eq!(shared[0]["name"], "Holiday 0");
    assert_eq!(shared[0]["group"], "Kids 0");
    assert_eq!(shared[0]["access"], "viewer");
    let kims = s.api(&s.kim, "GET", "/shared", None).await.json();
    assert_eq!(kims[0]["group"], Value::Null);

    // Alex's Shared by me lists it.
    let out = s.api(&s.alex, "GET", "/shared-by-me", None).await.json();
    assert_eq!(out[0]["shared_with_groups"][0]["name"], "Kids 0");

    // Changing the level reaches Gil.
    let reply = s
        .api(
            &s.alex,
            "PUT",
            &format!("/items/{}/group-shares/{}", f.holiday, f.group),
            Some(json!({ "level": "editor" })),
        )
        .await;
    assert_eq!(reply.json()["level"], "editor");
    let made = put_file(s, &s.gil, &f.holiday, "gil.txt", "hi").await;
    assert!(made.status.is_success(), "{}", made.text());

    // A group that doesn't exist, and someone else's group share, are
    // refused.
    let missing = s
        .api(
            &s.alex,
            "PUT",
            &format!(
                "/items/{}/group-shares/{}",
                f.holiday,
                accordion_types::GroupId::generate()
            ),
            Some(json!({ "level": "viewer" })),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    // Leaving the group takes it away.
    s.identity
        .set_group_members(f.group.parse().unwrap(), &[])
        .await
        .unwrap();
    assert!(hidden(
        &s.api(&s.gil, "GET", &format!("/items/{}", f.holiday), None)
            .await
    ));
    assert_eq!(
        s.api(&s.gil, "GET", "/shared", None).await.json(),
        json!([])
    );

    // Stop sharing removes groups' shares too.
    s.identity
        .set_group_members(f.group.parse().unwrap(), &[s.gil.id])
        .await
        .unwrap();
    let reply = s
        .api(
            &s.alex,
            "DELETE",
            &format!("/items/{}/shares", f.holiday),
            None,
        )
        .await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_eq!(
        s.api(&s.gil, "GET", "/shared", None).await.json(),
        json!([])
    );
}

#[tokio::test]
async fn managers_share_below_manager() {
    let server = start().await;
    let f = files(&server, 900).await;
    let max = &server.max;
    let item = server
        .api(max, "GET", &format!("/items/{}", f.holiday), None)
        .await;
    assert_eq!(item.json()["access"], "manager");
    let shares = server
        .api(max, "GET", &format!("/items/{}/shares", f.holiday), None)
        .await;
    assert_eq!(shares.status, StatusCode::OK);

    // Max shares, but makes nobody a manager.
    let lee = format!("/items/{}/shares/{}", f.holiday, f.lee);
    let given = server
        .api(max, "PUT", &lee, Some(json!({ "level": "editor" })))
        .await;
    assert_eq!(given.status, StatusCode::OK, "{}", given.text());
    let refused = server
        .api(max, "PUT", &lee, Some(json!({ "level": "manager" })))
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(
        refused.json()["error"],
        "Only the owner can make someone a manager, or change or remove a manager."
    );
    let everyone = server
        .api(max, "DELETE", &format!("/items/{}/shares", f.holiday), None)
        .await;
    assert_eq!(everyone.status, StatusCode::FORBIDDEN);

    // Once Alex makes Lee a manager, only Alex changes that.
    assert_eq!(
        share(&server, &f.holiday, &server.lee, "manager")
            .await
            .status,
        StatusCode::OK
    );
    let removed = server.api(max, "DELETE", &lee, None).await;
    assert_eq!(removed.status, StatusCode::FORBIDDEN);
    let removed = server.api(&server.alex, "DELETE", &lee, None).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn refuses_shares_that_make_no_sense() {
    let s = &start().await;
    let f = files(s, 0).await;
    let reply = share(s, &f.holiday, &s.alex, "viewer").await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let reply = share(s, &f.top, &s.lee, "viewer").await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let reply = share(s, &f.holiday, &s.lee, "owner").await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    // An editor can't share.
    let reply = s
        .api(
            &s.sam,
            "PUT",
            &format!("/items/{}/shares/{}", f.holiday, s.lee.id),
            Some(json!({ "level": "viewer" })),
        )
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn editors_work_inside_the_owners_folder() {
    let s = &start().await;
    let f = files(s, 0).await;
    let sam = &s.sam;

    // What Sam adds belongs to Alex, and counts toward Alex's space.
    let added = put_file(s, sam, &f.holiday, "from%20sam.txt", "hello")
        .await
        .json();
    assert_eq!(added["access"], "editor");
    assert_eq!(added["owner"], "alex");
    assert_eq!(s.api(sam, "GET", "/usage", None).await.json()["used"], 0);

    // A resumable upload too.
    let upload = id(s
        .api(
            sam,
            "POST",
            "/uploads",
            Some(json!({ "size": 2, "parent": f.holiday })),
        )
        .await);
    s.send(
        "PATCH",
        &format!("/api/drive/uploads/{upload}"),
        &[("authorization", &sam.bearer), ("upload-offset", "0")],
        "hi",
    )
    .await;
    let finished = s
        .api(
            sam,
            "POST",
            &format!("/uploads/{upload}/finish"),
            Some(json!({ "parent": f.holiday, "name": "hi.txt" })),
        )
        .await;
    assert_eq!(finished.status, StatusCode::OK, "{}", finished.text());

    // Sam can't move things out of the shared folder, or into their own
    // Drive.
    let sams = id(s.api(sam, "GET", "/top", None).await);
    for to in [&f.private, &sams] {
        let reply = s
            .api(
                sam,
                "PATCH",
                &format!("/items/{}", f.photo),
                Some(json!({ "parent": to })),
            )
            .await;
        assert!(
            hidden(&reply) || reply.status == StatusCode::CONFLICT,
            "{}: {}",
            reply.status,
            reply.text()
        );
    }

    // What Sam deletes goes to Alex's trash.
    s.api(sam, "DELETE", &format!("/items/{}", f.photo), None)
        .await;
    assert_eq!(s.api(sam, "GET", "/trash", None).await.json(), json!([]));
    let trash = s.api(&s.alex, "GET", "/trash", None).await.json();
    assert!(
        trash
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == f.photo.as_str())
    );

    // When Alex runs out of space, the message says so.
    s.storage.set_quota(s.alex.id, Some(1)).await.unwrap();
    let reply = put_file(s, sam, &f.holiday, "more.txt", "more").await;
    assert_eq!(reply.status, StatusCode::INSUFFICIENT_STORAGE);
    assert!(reply.json()["error"].as_str().unwrap().contains("owner"));
}

#[tokio::test]
async fn viewers_copy_into_their_own_drive() {
    let s = &start().await;
    let f = files(s, 0).await;
    let kim = &s.kim;
    for expected in ["Copy of beach.jpg", "Copy of beach (1).jpg"] {
        let copy = s
            .api(
                kim,
                "POST",
                &format!("/items/{}/copy", f.photo),
                Some(json!({ "name": "Copy of beach.jpg" })),
            )
            .await;
        assert_eq!(copy.status, StatusCode::CREATED, "{}", copy.text());
        let copy = copy.json();
        assert_eq!(copy["name"], expected);
        assert_eq!(copy["access"], "owner");
    }
    let kims = id(s.api(kim, "GET", "/top", None).await);
    let mine = s
        .api(kim, "GET", &format!("/items/{kims}/children"), None)
        .await
        .json();
    assert_eq!(mine.as_array().unwrap().len(), 2);
    assert_eq!(s.api(kim, "GET", "/usage", None).await.json()["used"], 12);
}

#[tokio::test]
async fn webdav_my_drive_shows_only_your_own_files() {
    let s = &start().await;
    files(s, 0).await;
    let reply = s
        .dav(&s.sam, "PROPFIND", "/Holiday%200/", &[("depth", "1")], "")
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
    let reply = s
        .dav(&s.sam, "GET", "/Holiday%200/beach.jpg", &[], "")
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

/// The names in a PROPFIND reply, decoded, without the folder itself.
fn listed(reply: &Reply, folder: &str) -> Vec<String> {
    let text = reply.text();
    let mut names: Vec<String> = text
        .split("<D:href>")
        .skip(1)
        .filter_map(|rest| rest.split("</D:href>").next())
        .filter(|href| href.trim_end_matches('/') != folder.trim_end_matches('/'))
        .map(|href| {
            let name = href.trim_end_matches('/').rsplit('/').next().unwrap();
            percent_decode(name)
        })
        .collect();
    names.sort();
    names
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() + 1 {
            out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

#[tokio::test]
async fn webdav_shared_lists_whats_shared_with_you() {
    let s = &start().await;
    let f = files(s, 0).await;
    let reply = s
        .shared_dav(&s.kim, "PROPFIND", "/", &[("depth", "1")], "")
        .await;
    assert_eq!(reply.status, StatusCode::MULTI_STATUS, "{}", reply.text());
    assert_eq!(listed(&reply, "/dav/shared/"), ["Holiday 0"]);
    // Lee has nothing shared, and Alex's own files aren't here.
    for person in [&s.lee, &s.alex] {
        let reply = s
            .shared_dav(person, "PROPFIND", "/", &[("depth", "1")], "")
            .await;
        assert_eq!(listed(&reply, "/dav/shared/"), Vec::<String>::new());
    }

    // Sam shares a folder with the same name with Kim. The older share
    // keeps its name, and the newer one gets its owner's.
    let sams = id(s.api(&s.sam, "GET", "/top", None).await);
    let theirs = id(s
        .api(
            &s.sam,
            "POST",
            &format!("/items/{sams}/children"),
            Some(json!({ "name": "Holiday 0" })),
        )
        .await);
    let reply = s
        .api(
            &s.sam,
            "PUT",
            &format!("/items/{theirs}/shares/{}", s.kim.id),
            Some(json!({ "level": "viewer" })),
        )
        .await;
    assert_eq!(reply.status, StatusCode::OK);
    let reply = s
        .shared_dav(&s.kim, "PROPFIND", "/", &[("depth", "1")], "")
        .await;
    assert_eq!(
        listed(&reply, "/dav/shared/"),
        ["Holiday 0", "Holiday 0 (sam)"]
    );

    // Inside, the folder's own files.
    let reply = s
        .shared_dav(&s.kim, "PROPFIND", "/Holiday%200/", &[("depth", "1")], "")
        .await;
    assert_eq!(listed(&reply, "/dav/shared/Holiday%200/"), ["beach.jpg"]);
    let reply = s
        .shared_dav(&s.kim, "GET", "/Holiday%200/beach.jpg", &[], "")
        .await;
    assert_eq!(reply.text(), "second");

    // Removing Kim works on the next request.
    s.api(
        &s.alex,
        "DELETE",
        &format!("/items/{}/shares/{}", f.holiday, s.kim.id),
        None,
    )
    .await;
    let reply = s
        .shared_dav(&s.kim, "GET", "/Holiday%200/beach.jpg", &[], "")
        .await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn webdav_shared_follows_each_persons_access() {
    let s = &start().await;
    let f = files(s, 0).await;
    let photo = "/Holiday%200/beach.jpg";

    // Kim, a viewer, can read but change nothing.
    let kim = &s.kim;
    let refused = [
        s.shared_dav(kim, "PUT", "/Holiday%200/new.txt", &[], "new")
            .await,
        s.shared_dav(kim, "PUT", photo, &[], "changed").await,
        s.shared_dav(kim, "MKCOL", "/Holiday%200/New", &[], "")
            .await,
        s.shared_dav(kim, "DELETE", photo, &[], "").await,
        s.shared_dav(
            kim,
            "MOVE",
            photo,
            &[("destination", "/dav/shared/Holiday%200/moved.jpg")],
            "",
        )
        .await,
    ];
    for reply in refused {
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.text());
    }
    assert_eq!(
        s.shared_dav(kim, "GET", photo, &[], "").await.text(),
        "second"
    );

    // Sam, an editor, can add, rename, and delete inside, but can't add to
    // the list of shares itself.
    let sam = &s.sam;
    let reply = s
        .shared_dav(sam, "PUT", "/Holiday%200/from%20sam.txt", &[], "hello")
        .await;
    assert!(
        reply.status.is_success(),
        "{}: {}",
        reply.status,
        reply.text()
    );
    let reply = s
        .shared_dav(sam, "MKCOL", "/Holiday%200/Sam's", &[], "")
        .await;
    assert!(reply.status.is_success(), "{}", reply.status);
    let reply = s
        .shared_dav(
            sam,
            "MOVE",
            "/Holiday%200/from%20sam.txt",
            &[("destination", "/dav/shared/Holiday%200/Sam's/hello.txt")],
            "",
        )
        .await;
    assert!(reply.status.is_success(), "{}", reply.status);
    let reply = s.shared_dav(sam, "MKCOL", "/Elsewhere", &[], "").await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    let reply = s.shared_dav(sam, "PUT", "/loose.txt", &[], "x").await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);

    // What Sam adds is Alex's, and what Sam deletes goes to Alex's trash.
    let inside = s
        .api(
            &s.alex,
            "GET",
            &format!("/items/{}/children", f.holiday),
            None,
        )
        .await
        .json();
    let names: Vec<_> = inside
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(names, ["Sam's", "beach.jpg"]);
    let reply = s.shared_dav(sam, "DELETE", photo, &[], "").await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let trash = s.api(&s.alex, "GET", "/trash", None).await.json();
    assert!(
        trash
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == f.photo.as_str())
    );

    // Nothing moves from the shared folder into Sam's own Drive.
    let reply = s
        .shared_dav(
            sam,
            "MOVE",
            "/Holiday%200/Sam's",
            &[("destination", "/dav/drive/Sam's")],
            "",
        )
        .await;
    assert!(!reply.status.is_success(), "{}", reply.status);

    // Lee sees nothing at all.
    let reply = s.shared_dav(&s.lee, "GET", photo, &[], "").await;
    assert_eq!(reply.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn ownership_passes_on_and_access_can_be_asked_for() {
    let s = &start().await;
    let f = files(s, 20_000).await;
    let sam_id = s.sam.id.to_string();

    // Alex offers the holiday folder to Sam, who sees it waiting.
    let offered = s
        .api(
            &s.alex,
            "PUT",
            &format!("/items/{}/transfer", f.holiday),
            Some(json!({ "to": sam_id })),
        )
        .await;
    assert_eq!(offered.status, StatusCode::OK, "{}", offered.text());
    let offer = offered.json();
    assert_eq!(offer["to"]["username"], "sam");
    assert_eq!(offer["from"]["username"], "alex");
    // Two versions of the photo.
    assert_eq!(offer["size"], 11);
    let path = format!("/items/{}/transfer", f.holiday);
    assert_eq!(s.api(&s.kim, "GET", &path, None).await.json(), Value::Null);
    assert_eq!(
        s.api(&s.sam, "GET", &path, None).await.json()["to"]["username"],
        "sam"
    );
    let waiting = s.api(&s.sam, "GET", "/transfers", None).await.json();
    assert_eq!(waiting.as_array().unwrap().len(), 1);
    assert_eq!(waiting[0]["item_view"]["name"], "Holiday 20000");
    let bell = s.api(&s.sam, "GET", "/notifications", None).await.json();
    assert_eq!(bell["notifications"][0]["action"], "ownership_offered");

    // Sam accepts, and it's at the top of Sam's My Drive.
    let accepted = s.api(&s.sam, "POST", &format!("{path}/accept"), None).await;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.text());
    let sams_top = id(s.api(&s.sam, "GET", "/top", None).await);
    let holiday = accepted.json();
    assert_eq!(holiday["access"], "owner");
    assert_eq!(holiday["parent"], json!(sams_top));
    let item = format!("/items/{}", f.holiday);
    assert_eq!(
        s.api(&s.alex, "GET", &item, None).await.json()["access"],
        "editor"
    );
    assert_eq!(
        s.api(&s.kim, "GET", &item, None).await.json()["access"],
        "viewer"
    );
    let bell = s.api(&s.alex, "GET", "/notifications", None).await.json();
    assert_eq!(bell["notifications"][0]["action"], "ownership_transferred");
    assert!(
        s.api(&s.sam, "GET", "/transfers", None)
            .await
            .json()
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Lee asks for Alex's private folder, and for something that doesn't
    // exist, and hears the same.
    let ask = |item: String| async move {
        s.api(
            &s.lee,
            "POST",
            &format!("/items/{item}/access-requests"),
            Some(json!({ "message": "For the trip" })),
        )
        .await
    };
    let real = ask(f.private.clone()).await;
    let made_up = ask(accordion_types::ItemId::generate().to_string()).await;
    assert_eq!(real.status, StatusCode::ACCEPTED);
    assert_eq!((made_up.status, made_up.body), (real.status, real.body));
    let requests = format!("/items/{}/access-requests", f.private);
    let asked = s.api(&s.alex, "GET", &requests, None).await.json();
    assert_eq!(asked[0]["user"]["username"], "lee");
    assert_eq!(asked[0]["message"], "For the trip");
    let bell = s.api(&s.alex, "GET", "/notifications", None).await.json();
    assert_eq!(bell["notifications"][0]["action"], "access_requested");

    // Sharing it answers the request.
    assert_eq!(
        share(s, &f.private, &s.lee, "viewer").await.status,
        StatusCode::OK
    );
    let asked = s.api(&s.alex, "GET", &requests, None).await.json();
    assert_eq!(asked, json!([]));
}

#[tokio::test]
async fn shortcuts_lead_to_shared_items_and_stay_when_access_ends() {
    let s = &start().await;
    let f = files(s, 30_000).await;
    let kims_top = id(s.api(&s.kim, "GET", "/top", None).await);
    let add = |target: String, folder: String| async move {
        s.api(
            &s.kim,
            "POST",
            "/shortcuts",
            Some(json!({ "target": target, "folder": folder })),
        )
        .await
    };

    // Kim adds the holiday folder to her My Drive.
    let added = add(f.holiday.clone(), kims_top.clone()).await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.text());
    let shortcut = added.json();
    let shortcut_id = shortcut["id"].as_str().unwrap().to_owned();
    assert_eq!(shortcut["name"], "Holiday 30000");
    assert_eq!(shortcut["folder"], true);
    assert_eq!(shortcut["item"]["access"], "viewer");
    assert_eq!(shortcut["item"]["owner"], "alex");
    let listed_at = format!("/items/{kims_top}/shortcuts");
    let listed = s.api(&s.kim, "GET", &listed_at, None).await.json();
    assert_eq!(listed[0]["id"], shortcut_id.as_str());
    // Her folder's items don't include it, so nothing else sees it as an
    // item.
    let children = s
        .api(&s.kim, "GET", &format!("/items/{kims_top}/children"), None)
        .await
        .json();
    assert!(children.as_array().unwrap().is_empty(), "{children}");

    // Only in her own My Drive, and once in each folder.
    assert_eq!(
        add(f.photo.clone(), f.holiday.clone()).await.status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        add(f.holiday.clone(), kims_top.clone()).await.status,
        StatusCode::CONFLICT
    );
    assert!(hidden(&add(f.private.clone(), kims_top.clone()).await));

    // Renaming and moving.
    let path = format!("/shortcuts/{shortcut_id}");
    let renamed = s
        .api(&s.kim, "PATCH", &path, Some(json!({ "name": "Trip" })))
        .await;
    assert_eq!(renamed.json()["name"], "Trip");
    let kept = id(s
        .api(
            &s.kim,
            "POST",
            &format!("/items/{kims_top}/children"),
            Some(json!({ "name": "Kept" })),
        )
        .await);
    let moved = s
        .api(&s.kim, "PATCH", &path, Some(json!({ "folder": kept })))
        .await;
    assert_eq!(moved.json()["parent"], kept.as_str());

    // Unshared, it stays with its name and without the item.
    let unshared = s
        .api(
            &s.alex,
            "DELETE",
            &format!("/items/{}/shares/{}", f.holiday, s.kim.id),
            None,
        )
        .await;
    assert!(unshared.status.is_success(), "{}", unshared.text());
    let listed = s
        .api(&s.kim, "GET", &format!("/items/{kept}/shortcuts"), None)
        .await
        .json();
    assert_eq!(listed[0]["name"], "Trip");
    assert_eq!(listed[0]["folder"], true);
    assert_eq!(listed[0]["item"], Value::Null);

    // Removing it, and undoing that.
    assert_eq!(
        s.api(&s.kim, "DELETE", &path, None).await.status,
        StatusCode::NO_CONTENT
    );
    let listed = s
        .api(&s.kim, "GET", &format!("/items/{kept}/shortcuts"), None)
        .await
        .json();
    assert!(listed.as_array().unwrap().is_empty());
    let back = s
        .api(&s.kim, "POST", &format!("{path}/restore"), None)
        .await;
    assert_eq!(back.status, StatusCode::OK, "{}", back.text());
    assert!(hidden(&s.api(&s.alex, "DELETE", &path, None).await));
}
