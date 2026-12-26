//! Who may read a blob back: its uploader, the operator, or a seat that can see a line carrying
//! it. A seat that only learned the id gets the same answer as for an id the store never held.

use std::path::PathBuf;
use std::sync::Arc;

use letibot_room::client::Client;
use letibot_room::server::Server;
use letibot_room::{Event, Refused, Request, Response, Room, Seat, Speaker, room_name};

const P: &str = "aaaaaaaaaaaa";

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn connect(server: &Server, name: &str, seat: Seat) -> Client {
    let wake = Arc::new(|_: &Event| {});
    let room = room_name(&server.name(), P);
    Client::connect_as(server.path(), Speaker::top_level(name), room, seat, wake)
        .unwrap_or_else(|e| panic!("`{name}` must connect: {e}"))
}

fn ask(c: &Client, r: Request) -> Response {
    c.request(&r).expect("an answer")
}

fn get(c: &Client, id: &str) -> Response {
    ask(
        c,
        Request::GetBlob {
            id: id.into(),
            offset: 0,
        },
    )
}

fn readable(r: &Response) -> bool {
    match r {
        Response::BlobPart { .. } => true,
        Response::Refused {
            why: Refused::UnknownBlob { .. },
            ..
        } => false,
        other => panic!("a blob read answers bytes or unknown: {other:?}"),
    }
}

fn say(c: &Client, id: &str, attachments: Vec<String>) -> Response {
    ask(
        c,
        Request::Say {
            id: id.into(),
            room: String::new(),
            text: "look".into(),
            to: None,
            thread: None,
            refs: Vec::new(),
            attachments,
            kind: Default::default(),
        },
    )
}

#[test]
fn a_blob_in_a_dm_is_read_by_its_two_ends_only() {
    let dir =
        Scratch(std::env::temp_dir().join(format!("letibot-room-blob-acl-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(&dir.0).unwrap();
    let server = Server::serve(&dir.0.join("room.sock"), Room::new()).expect("a coordinator");
    server.with_chat_store(&dir.0.join("chat.json"));
    let a = connect(&server, "s-a", Seat::Session);
    let b = connect(&server, "s-b", Seat::Session);
    let c = connect(&server, "s-c", Seat::Session);

    let blob = match ask(
        &a,
        Request::PutBlob {
            upload: "up1".into(),
            name: "note.txt".into(),
            mime: "text/plain".into(),
            part: 0,
            last: true,
            data: letibot_room::blob::encode_base64(b"between a and b"),
        },
    ) {
        Response::Blob {
            attachment: Some(blob),
        } => blob,
        other => panic!("the upload finishes: {other:?}"),
    };
    // Before any line names it, only the uploader reads it.
    assert!(readable(&get(&a, &blob.id)));
    assert!(!readable(&get(&b, &blob.id)));
    assert!(!readable(&get(&c, &blob.id)));

    match ask(
        &a,
        Request::Dm {
            id: "1".into(),
            to: "s-b".into(),
            text: "for you".into(),
            thread: None,
            attachments: vec![blob.id.clone()],
        },
    ) {
        Response::Said { .. } => {}
        other => panic!("the dm is said: {other:?}"),
    }
    assert!(readable(&get(&b, &blob.id)), "the addressee sees the line");
    assert!(!readable(&get(&c, &blob.id)), "a third seat does not");
    // Nor can the third seat carry it into a room it can see.
    match say(&c, "2", vec![blob.id.clone()]) {
        Response::Refused {
            why: Refused::UnknownBlob { id },
            ..
        } => assert_eq!(id, blob.id),
        other => panic!("a blob the seat cannot read is not attached: {other:?}"),
    }
    // The addressee may pass it on, and then the room can read it.
    match say(&b, "3", vec![blob.id.clone()]) {
        Response::Said { .. } => {}
        other => panic!("a reader of the line may attach it: {other:?}"),
    }
    assert!(readable(&get(&c, &blob.id)));
    server.stop();
}
