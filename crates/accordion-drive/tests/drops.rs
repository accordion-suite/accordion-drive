//! Links that take files (decision 41): guests give a name, send files in
//! pieces, see and take back what they sent, and the folder's people review
//! what waits.

mod common;

use axum::http::StatusCode;
use common::{Person, Reply, Server, start};
use serde_json::{Value, json};

fn id(reply: Reply) -> String {
    assert!(
        reply.status.is_success(),
        "{} {}",
        reply.status,
        reply.text()
    );
    reply.json()["id"].as_str().unwrap().to_owned()
}

async fn folder(server: &Server, person: &Person, parent: &str, name: &str) -> String {
    id(server
        .api(
            person,
            "POST",
            &format!("/items/{parent}/children"),
            Some(json!({ "name": name })),
        )
        .await)
}

async fn file(server: &Server, person: &Person, parent: &str, name: &str, body: &str) -> String {
    id(server
        .send(
            "PUT",
            &format!("/api/drive/items/{parent}/children/{name}"),
            &[("authorization", &person.bearer)],
            body.to_owned(),
        )
        .await)
}

async fn link(server: &Server, person: &Person, item: &str, settings: Value) -> String {
    let reply = server
        .api(
            person,
            "POST",
            &format!("/items/{item}/links"),
            Some(settings),
        )
        .await;
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
    let url = reply.json()["url"].as_str().unwrap().to_owned();
    url.strip_prefix("https://f8q2m.accordion.example.com")
        .unwrap()
        .to_owned()
}

fn doesnt_work(reply: &Reply) {
    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.text());
    assert!(reply.text().contains("This link doesn't work"));
}

/// Gives a name on the link's page, and returns the guest's cookie.
async fn guest(server: &Server, path: &str, name: &str, folder: Option<&str>) -> String {
    let form = [("content-type", "application/x-www-form-urlencoded")];
    let body = match folder {
        Some(folder) => format!("name={name}&folder={folder}"),
        None => format!("name={name}"),
    };
    let reply = server
        .link("POST", &format!("{path}/guest"), &form, body)
        .await;
    assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.text());
    let cookie = reply.headers["set-cookie"].to_str().unwrap();
    assert!(
        cookie.contains("HttpOnly") && cookie.contains("Secure") && cookie.contains("SameSite"),
        "{cookie}"
    );
    cookie.split(';').next().unwrap().to_owned()
}

/// Sends a file the way the link page's script does: start, one piece,
/// finish. Returns the finish reply, or the first that failed.
async fn send(
    server: &Server,
    path: &str,
    cookie: &str,
    name: &str,
    body: &str,
    folder: Option<&str>,
) -> Reply {
    let headers = [
        ("cookie", cookie),
        ("x-accordion-guest", "1"),
        ("content-type", "application/json"),
    ];
    let started = server
        .link(
            "POST",
            &format!("{path}/uploads"),
            &headers,
            json!({ "name": name, "size": body.len(), "folder": folder }).to_string(),
        )
        .await;
    if started.status != StatusCode::CREATED {
        return started;
    }
    let upload = started.json()["id"].as_str().unwrap().to_owned();
    let piece = server
        .link(
            "PATCH",
            &format!("{path}/uploads/{upload}"),
            &[
                ("cookie", cookie),
                ("x-accordion-guest", "1"),
                ("upload-offset", "0"),
            ],
            body.to_owned(),
        )
        .await;
    if piece.status != StatusCode::OK {
        return piece;
    }
    assert_eq!(piece.json()["received"], body.len());
    server
        .link(
            "POST",
            &format!("{path}/uploads/{upload}/finish"),
            &[("cookie", cookie), ("x-accordion-guest", "1")],
            "",
        )
        .await
}

async fn take_back(server: &Server, path: &str, cookie: &str, upload: &str) -> Reply {
    server
        .link(
            "DELETE",
            &format!("{path}/uploads/{upload}"),
            &[("cookie", cookie), ("x-accordion-guest", "1")],
            "",
        )
        .await
}

async fn names(server: &Server, person: &Person, folder: &str) -> Vec<String> {
    let reply = server
        .api(person, "GET", &format!("/items/{folder}/children"), None)
        .await;
    reply
        .json()
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_file_drop_takes_files_from_a_named_guest_and_shows_nothing_else() {
    let server = start().await;
    let alex = &server.alex;
    let top = id(server.api(alex, "GET", "/top", None).await);
    let wedding = folder(&server, alex, &top, "Wedding").await;
    let mine = file(&server, alex, &wedding, "beach.jpg", "mine").await;
    let path = link(
        &server,
        alex,
        &wedding,
        json!({ "expires": "30d", "kind": "upload" }),
    )
    .await;

    // The page shows the folder's name and asks for a name, nothing more.
    let page = server.link("GET", &path, &[], "").await;
    assert_eq!(page.status, StatusCode::OK);
    let text = page.text();
    assert!(
        text.contains("asked you for files") && text.contains("<h1>Wedding</h1>"),
        "{text}"
    );
    assert!(text.contains("Your name"), "{text}");
    assert!(!text.contains("beach.jpg"), "{text}");
    for kind in ["i", "download", "thumbnail", "preview"] {
        doesnt_work(
            &server
                .link("GET", &format!("{path}/{kind}/{mine}"), &[], "")
                .await,
        );
    }
    doesnt_work(
        &server
            .link("GET", &format!("{path}/download/{wedding}"), &[], "")
            .await,
    );

    // Nothing arrives before a name, or without the script's header.
    let refused = send(&server, &path, "", "a.jpg", "a", None).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.text());
    let jo = guest(&server, &path, "Jo", None).await;
    let no_header = server
        .link(
            "POST",
            &format!("{path}/uploads"),
            &[("cookie", &jo), ("content-type", "application/json")],
            json!({ "name": "a.jpg", "size": 1 }).to_string(),
        )
        .await;
    assert_eq!(no_header.status, StatusCode::BAD_REQUEST);
    // A blank name starts no session.
    let form = [("content-type", "application/x-www-form-urlencoded")];
    let blank = server
        .link("POST", &format!("{path}/guest"), &form, "name=++")
        .await;
    assert!(blank.headers.get("set-cookie").is_none());

    let page = server.link("GET", &path, &[("cookie", &jo)], "").await;
    assert!(page.text().contains("Sending as Jo."), "{}", page.text());
    assert!(page.text().contains("<script src=\"/links.js\">"));
    let policy = page.headers["content-security-policy"].to_str().unwrap();
    assert!(policy.contains("script-src 'self'") && policy.contains("connect-src 'self'"));
    let script = server.link("GET", "/links.js", &[], "").await;
    assert_eq!(script.status, StatusCode::OK);
    assert!(
        script.headers["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );

    // A taken name gets a number, so nothing is replaced.
    let sent = send(&server, &path, &jo, "beach.jpg", "theirs", None).await;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.text());
    let sent = sent.json();
    assert_eq!(sent["name"], "beach (2).jpg");
    assert_eq!(sent["state"], "saved");
    assert_eq!(sent["removable"], true);
    let upload = sent["id"].as_str().unwrap().to_owned();
    let mut listed = names(&server, alex, &wedding).await;
    listed.sort();
    assert_eq!(listed, ["beach (2).jpg", "beach.jpg"]);

    // Its details and activity name the sender, and Alex hears about it.
    let children = server
        .api(alex, "GET", &format!("/items/{wedding}/children"), None)
        .await
        .json();
    let theirs = children
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == "beach (2).jpg")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let facts = server
        .api(alex, "GET", &format!("/items/{theirs}/facts"), None)
        .await
        .json();
    assert_eq!(facts["sent_by"], "Jo");
    let activity = server
        .api(alex, "GET", &format!("/items/{theirs}/activity"), None)
        .await
        .text();
    assert!(activity.contains("\"sender\":\"Jo\""), "{activity}");
    let notifications = server.api(alex, "GET", "/notifications", None).await.text();
    assert!(notifications.contains("link_uploaded"), "{notifications}");

    // Jo's page lists it, and Jo can take it back, for good.
    let page = server.link("GET", &path, &[("cookie", &jo)], "").await;
    assert!(page.text().contains("beach (2).jpg"), "{}", page.text());
    // Someone else, from another browser, can't.
    let sam = guest(&server, &path, "Sam", None).await;
    let page = server.link("GET", &path, &[("cookie", &sam)], "").await;
    assert!(!page.text().contains("beach (2).jpg"), "{}", page.text());
    assert_eq!(
        take_back(&server, &path, &sam, &upload).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        take_back(&server, &path, &jo, &upload).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(names(&server, alex, &wedding).await, ["beach.jpg"]);
    let trash = server.api(alex, "GET", "/trash", None).await.text();
    assert!(!trash.contains("beach (2).jpg"), "{trash}");

    // Once Alex changes a file Jo sent, it's Alex's to delete.
    let sent = send(&server, &path, &jo, "speech.txt", "draft", None)
        .await
        .json();
    let upload = sent["id"].as_str().unwrap().to_owned();
    file(&server, alex, &wedding, "speech.txt", "edited").await;
    let late = take_back(&server, &path, &jo, &upload).await;
    assert_eq!(late.status, StatusCode::CONFLICT, "{}", late.text());
    assert!(
        names(&server, alex, &wedding)
            .await
            .contains(&"speech.txt".to_owned())
    );
    let page = server.link("GET", &path, &[("cookie", &jo)], "").await;
    assert!(!page.text().contains("data-remove"), "{}", page.text());

    // "Not Jo?" forgets the guest in this browser.
    let leave = server
        .link("POST", &format!("{path}/guest/leave"), &form, "")
        .await;
    assert!(
        leave.headers["set-cookie"]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
}

#[tokio::test]
async fn files_held_for_review_wait_outside_the_folder_within_the_links_limit() {
    let server = start().await;
    let (alex, sam, kim) = (&server.alex, &server.sam, &server.kim);
    let top = id(server.api(alex, "GET", "/top", None).await);
    let photos = folder(&server, alex, &top, "Photos").await;
    let day_two = folder(&server, alex, &photos, "Day two").await;
    file(&server, alex, &photos, "cake.jpg", "cake").await;
    for (person, level) in [(sam, "editor"), (kim, "viewer")] {
        let reply = server
            .api(
                alex,
                "PUT",
                &format!("/items/{photos}/shares/{}", person.id),
                Some(json!({ "level": level })),
            )
            .await;
        assert!(reply.status.is_success());
    }
    let path = link(
        &server,
        alex,
        &photos,
        json!({ "expires": "7d", "kind": "both", "review": true, "size_limit": 10 }),
    )
    .await;

    // The folder shows, with a place to send files.
    let page = server.link("GET", &path, &[], "").await;
    assert!(page.text().contains("cake.jpg") && page.text().contains("Send files"));
    let jo = guest(&server, &path, "Jo", None).await;

    let held = send(&server, &path, &jo, "one.jpg", "123456", None).await;
    assert_eq!(held.status, StatusCode::OK, "{}", held.text());
    assert_eq!(held.json()["state"], "held");
    let first = held.json()["id"].as_str().unwrap().to_owned();
    assert!(
        !names(&server, alex, &photos)
            .await
            .contains(&"one.jpg".to_owned())
    );

    // Reviewers see it and can look at it; viewers can't.
    let waiting = server
        .api(sam, "GET", &format!("/items/{photos}/held"), None)
        .await
        .json();
    assert_eq!(waiting.as_array().unwrap().len(), 1);
    assert_eq!(waiting[0]["sender"], "Jo");
    assert_eq!(waiting[0]["name"], "one.jpg");
    let looked = server
        .api(alex, "GET", &format!("/held/{first}/content"), None)
        .await;
    assert_eq!(looked.text(), "123456");
    assert!(
        looked.headers["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );
    assert!(
        !server
            .api(kim, "GET", &format!("/items/{photos}/held"), None)
            .await
            .status
            .is_success()
    );
    assert!(
        !server
            .api(kim, "POST", &format!("/held/{first}/accept"), None)
            .await
            .status
            .is_success()
    );

    // The limit counts what's kept: 6 of 10 bytes.
    let over = send(&server, &path, &jo, "two.jpg", "123456", None).await;
    assert_eq!(
        over.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        over.text()
    );
    assert!(
        over.text().contains("room for 4 bytes more"),
        "{}",
        over.text()
    );
    // Taking one back gives its room back.
    assert_eq!(
        take_back(&server, &path, &jo, &first).await.status,
        StatusCode::NO_CONTENT
    );
    let second = send(&server, &path, &jo, "two.jpg", "123456", None)
        .await
        .json();
    let second = second["id"].as_str().unwrap().to_owned();

    // Sam accepts it into the folder.
    let accepted = server
        .api(sam, "POST", &format!("/held/{second}/accept"), None)
        .await;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.text());
    assert_eq!(accepted.json()["name"], "two.jpg");
    assert!(
        names(&server, alex, &photos)
            .await
            .contains(&"two.jpg".to_owned())
    );
    assert!(
        server
            .api(alex, "GET", &format!("/items/{photos}/held"), None)
            .await
            .json()
            .as_array()
            .unwrap()
            .is_empty()
    );

    // A file into a folder inside, through a link that views too; Alex
    // deletes it without saving.
    let inside = send(&server, &path, &jo, "three.jpg", "1234", Some(&day_two)).await;
    assert_eq!(inside.status, StatusCode::OK, "{}", inside.text());
    let third = inside.json()["id"].as_str().unwrap().to_owned();
    let waiting = server
        .api(alex, "GET", &format!("/items/{day_two}/held"), None)
        .await
        .json();
    assert_eq!(waiting[0]["name"], "three.jpg");
    let refused = server
        .api(alex, "DELETE", &format!("/held/{third}"), None)
        .await;
    assert_eq!(refused.status, StatusCode::NO_CONTENT);
    assert!(names(&server, alex, &day_two).await.is_empty());

    // The link's sent bytes show to its owner.
    let links = server
        .api(alex, "GET", &format!("/items/{photos}/links"), None)
        .await
        .json();
    assert_eq!(links[0]["kind"], "both");
    assert_eq!(links[0]["review"], true);
    assert_eq!(links[0]["size_limit"], 10);
    assert_eq!(links[0]["sent"], 6);
}

#[tokio::test]
async fn only_folders_take_files_and_a_link_stops_when_its_maker_cant_add_files() {
    let server = start().await;
    let (alex, sam) = (&server.alex, &server.sam);
    let top = id(server.api(alex, "GET", "/top", None).await);
    let shared = folder(&server, alex, &top, "Shared").await;
    let lease = file(&server, alex, &top, "lease.pdf", "%PDF").await;

    for (item, settings) in [
        (&lease, json!({ "expires": "1d", "kind": "upload" })),
        (&shared, json!({ "expires": "1d", "review": true })),
        (
            &shared,
            json!({ "expires": "1d", "kind": "view", "size_limit": 5 }),
        ),
        (
            &shared,
            json!({ "expires": "1d", "kind": "upload", "size_limit": 0 }),
        ),
    ] {
        let reply = server
            .api(
                alex,
                "POST",
                &format!("/items/{item}/links"),
                Some(settings),
            )
            .await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.text());
    }
    // A view-only link has no name form.
    let viewing = link(&server, alex, &shared, json!({ "expires": "1d" })).await;
    assert!(
        !server
            .link("GET", &viewing, &[], "")
            .await
            .text()
            .contains("Your name")
    );

    // Sam, an editor, makes a file drop; once Alex stops sharing, it takes
    // nothing more.
    let reply = server
        .api(
            alex,
            "PUT",
            &format!("/items/{shared}/shares/{}", sam.id),
            Some(json!({ "level": "editor" })),
        )
        .await;
    assert!(reply.status.is_success());
    let path = link(
        &server,
        sam,
        &shared,
        json!({ "expires": "1d", "kind": "upload" }),
    )
    .await;
    let jo = guest(&server, &path, "Jo", None).await;
    let sent = send(&server, &path, &jo, "a.txt", "a", None).await;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.text());
    // It counts toward Alex's storage, as the folder's owner.
    let saved = names(&server, alex, &shared).await;
    assert_eq!(saved, ["a.txt"]);
    let reply = server
        .api(
            alex,
            "DELETE",
            &format!("/items/{shared}/shares/{}", sam.id),
            None,
        )
        .await;
    assert!(reply.status.is_success());
    let refused = send(&server, &path, &jo, "b.txt", "b", None).await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.text());
}
