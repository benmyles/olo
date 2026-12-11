//! Versioned messages between the Armada daemon and the Vault service. This module takes
//! an established connection. The service entry point decides which connections to give it.

use std::io::{self, Read, Write};

use olo_armada_proto::{VaultFieldPayload, VaultItemDetail, VaultItemSummary};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

use crate::db::StoredVaultItem;
use crate::vault_store::{FieldUse, MoveReceipt, VaultError, VaultStore};

const VERSION: u16 = 1;
// A legacy item includes a ciphertext encoded as a JSON byte array. Allow up to four times
// the public daemon's 4 MiB request limit, plus its envelope and metadata.
const MAX_FRAME: usize = 20 * 1024 * 1024;
const MAX_ITEMS_IN_MOVE: usize = 100_000;
const MAX_MOVE_BYTES: usize = 128 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Message {
    version: u16,
    request: Call,
}

#[derive(Serialize, Deserialize)]
pub enum Call {
    List { tree: String },
    Add { item: VaultItemSummary, creator: Option<String>, fields: Vec<VaultFieldPayload> },
    Creator { tree: String, item: String },
    Remove { tree: String, item: String },
    Read { tree: String, item: String, field: Option<String>, reported_actor: String, use_for: FieldUse },
    SshKeys { tree: String },
    SshSign { tree: String, item: String, blob: Vec<u8>, data: Vec<u8>, flags: u32, reported_actor: String },
    Move { rows: usize },
}

#[derive(Serialize, Deserialize)]
pub enum Reply {
    List(Vec<VaultItemSummary>),
    Added(VaultItemSummary),
    Creator(Option<String>),
    Removed(bool),
    Read(VaultItemDetail),
    SshKeys(Vec<(Vec<u8>, String, String)>),
    Signature(Vec<u8>),
    Moved(MoveReceipt),
    Refused { code: String, message: String },
}

fn read_frame<T: DeserializeOwned>(stream: &mut impl Read) -> io::Result<T> {
    read_budgeted_frame(stream, &mut (MAX_FRAME + 4))
}

fn read_budgeted_frame<T: DeserializeOwned>(stream: &mut impl Read, remaining: &mut usize) -> io::Result<T> {
    let mut size = [0; 4];
    stream.read_exact(&mut size)?;
    let len = u32::from_be_bytes(size) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Vault message is too large"));
    }
    *remaining = remaining.checked_sub(4 + len).ok_or_else(|| io::Error::new(io::ErrorKind::FileTooLarge, "The old Vault exceeds the byte limit for a move."))?;
    let mut body = Zeroizing::new(vec![0; len]);
    stream.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Vault message could not be decoded"))
}

fn write_frame(stream: &mut impl Write, value: &impl Serialize) -> io::Result<()> {
    write_budgeted_frame(stream, value, &mut (MAX_FRAME + 4))
}

fn write_budgeted_frame(stream: &mut impl Write, value: &impl Serialize, remaining: &mut usize) -> io::Result<()> {
    let mut body = Zeroizing::new(Vec::new());
    serde_json::to_writer(&mut *body, value).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Vault message could not be encoded"))?;
    if body.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Vault message is too large"));
    }
    *remaining = remaining.checked_sub(4 + body.len()).ok_or_else(|| io::Error::new(io::ErrorKind::FileTooLarge, "The old Vault exceeds the byte limit for a move."))?;
    stream.write_all(&(body.len() as u32).to_be_bytes())?;
    stream.write_all(&body)
}

pub fn ask(mut stream: impl Read + Write, request: Call) -> io::Result<Reply> {
    write_frame(&mut stream, &Message { version: VERSION, request })?;
    read_frame(&mut stream)
}

pub fn move_legacy(mut stream: impl Read + Write, key: Zeroizing<[u8; 32]>, rows: &[StoredVaultItem]) -> Result<MoveReceipt, VaultError> {
    if rows.len() > MAX_ITEMS_IN_MOVE {
        return Err(VaultError::Invalid("The old Vault has too many items to move in one request."));
    }
    write_frame(&mut stream, &Message { version: VERSION, request: Call::Move { rows: rows.len() } })?;
    let mut remaining = MAX_MOVE_BYTES - key.len();
    stream.write_all(&*key)?;
    drop(key);
    for row in rows {
        write_budgeted_frame(&mut stream, row, &mut remaining).map_err(move_frame_error)?;
    }
    match read_frame(&mut stream)? {
        Reply::Moved(receipt) => Ok(receipt),
        _ => Err(VaultError::Invalid("The Vault service did not confirm the move. The old Vault is intact.")),
    }
}

pub fn serve_one(store: &VaultStore, mut stream: impl Read + Write) -> io::Result<()> {
    serve_with_move_limit(store, &mut stream, MAX_MOVE_BYTES)
}

fn serve_with_move_limit(store: &VaultStore, mut stream: impl Read + Write, move_limit: usize) -> io::Result<()> {
    let Message { version, request } = read_frame(&mut stream)?;
    let answer =
        if version == VERSION { answer(store, &mut stream, request, move_limit) } else { Err(VaultError::Invalid("The Vault service and the Armada daemon use different protocol versions.")) };
    let reply = answer.unwrap_or_else(|error| {
        let code = match error {
            VaultError::Missing => "not_found",
            VaultError::Field => "vault_field_forbidden",
            VaultError::SshKey => "vault_key_missing",
            _ => "vault_service_error",
        };
        Reply::Refused { code: code.to_owned(), message: error.to_string() }
    });
    write_frame(&mut stream, &reply)
}

fn answer(store: &VaultStore, stream: &mut impl Read, request: Call, move_limit: usize) -> Result<Reply, VaultError> {
    Ok(match request {
        Call::List { tree } => Reply::List(store.list(&tree)?),
        Call::Add { item, creator, fields } => Reply::Added(store.add(item, creator.as_deref(), &fields)?),
        Call::Creator { tree, item } => Reply::Creator(store.creator(&tree, &item)?),
        Call::Remove { tree, item } => Reply::Removed(store.remove(&tree, &item)?),
        Call::Read { tree, item, field, reported_actor, use_for } => Reply::Read(store.read(&tree, &item, field.as_deref(), &reported_actor, use_for)?),
        Call::SshKeys { tree } => Reply::SshKeys(store.ssh_keys(&tree)?),
        Call::SshSign { tree, item, blob, data, flags, reported_actor } => Reply::Signature(store.ssh_sign(&tree, &item, &blob, &data, flags, &reported_actor)?),
        Call::Move { rows } => {
            if rows > MAX_ITEMS_IN_MOVE {
                return Err(VaultError::Invalid("The old Vault has too many items to move in one request."));
            }
            let mut key = Zeroizing::new([0; 32]);
            let mut remaining = move_limit.checked_sub(key.len()).ok_or(VaultError::Invalid("The old Vault exceeds the byte limit for a move."))?;
            stream.read_exact(&mut *key)?;
            let mut items: Vec<StoredVaultItem> = Vec::new();
            for _ in 0..rows {
                items.push(read_budgeted_frame(stream, &mut remaining).map_err(move_frame_error)?);
            }
            Reply::Moved(store.move_legacy(key, &items)?)
        }
    })
}

fn move_frame_error(why: io::Error) -> VaultError {
    if why.kind() == io::ErrorKind::FileTooLarge { VaultError::Invalid("The old Vault exceeds the byte limit for a move.") } else { why.into() }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use olo_armada_proto::VaultFieldPayload;

    use super::*;
    use crate::engine::tests::TestDir;
    use crate::{Db, VaultCrypto, vault::KEY_FILE};

    fn scratch() -> TestDir {
        TestDir(std::env::temp_dir().join(format!("armada-vault-test-{}", olo_armada_proto::new_id())))
    }

    fn with_service<T>(store: &VaultStore, ask: impl FnOnce(UnixStream) -> T) -> T {
        let (client, server) = UnixStream::pair().unwrap();
        const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(30);
        for stream in [&client, &server] {
            stream.set_read_timeout(Some(HANG_GUARD)).unwrap();
            stream.set_write_timeout(Some(HANG_GUARD)).unwrap();
        }
        std::thread::scope(|scope| {
            let request = scope.spawn(|| serve_one(store, server).unwrap());
            let answer = ask(client);
            request.join().unwrap();
            answer
        })
    }

    fn field(key: &str, value: &str) -> VaultFieldPayload {
        VaultFieldPayload { key: key.to_owned(), label: key.to_owned(), value: value.to_owned(), secret: true }
    }

    fn old_item(db: &Db, crypto: &VaultCrypto, tree: &str, id: &str, title: &str, field: VaultFieldPayload) {
        let name = field.key.clone();
        let sealed = crypto.seal_fields(tree, id, &[field]).unwrap();
        db.upsert_vault_item(id, tree, title, "LOGIN", None, None, None, &[name], &sealed, ("dana", None)).unwrap();
    }

    fn ssh_pem() -> Zeroizing<String> {
        let mut der = Zeroizing::new([0; 48]);
        der[..16].copy_from_slice(&[0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20]);
        getrandom::fill(&mut der[16..]).unwrap();
        let body = Zeroizing::new(STANDARD.encode(der.as_slice()));
        Zeroizing::new(format!("-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n", body.as_str()))
    }

    #[test]
    fn a_move_without_a_receipt_can_resume_and_a_rollback_cannot_replace_an_item() {
        let test = scratch();
        let old = test.join("old");
        let new = test.join("new");
        let db = Db::open(old.join("armada.db")).unwrap();
        let pem = ssh_pem();
        let crypto = VaultCrypto::open(&old).unwrap();
        old_item(&db, &crypto, "docs", "login", "Test login", field("password", "fixture-password"));
        old_item(&db, &crypto, "site", "deploy", "Test SSH key", field("private_key", &pem));
        drop(crypto);

        let store = VaultStore::open(&new).unwrap();
        assert!(
            db.move_legacy_vault(|key, rows| {
                with_service(&store, |client| move_legacy(client, key, rows))?;
                Err(VaultError::Invalid("test lost the receipt after commit"))
            })
            .is_err()
        );
        assert!(old.join(KEY_FILE).is_file());
        assert!(db.get_vault_item("site", "deploy").is_ok());
        drop(store);

        let store = VaultStore::open(&new).unwrap();
        let migrate = |key, rows: &[StoredVaultItem]| with_service(&store, |client| move_legacy(client, key, rows));
        db.move_legacy_vault(migrate).unwrap();
        assert!(!old.join(KEY_FILE).exists());
        assert!(db.list_vault_items("site").unwrap().is_empty());
        assert!(db.list_vault_items("docs").unwrap().is_empty());
        assert_eq!(store.list("site").unwrap().len(), 1);

        let rolled_back = VaultCrypto::open(&old).unwrap();
        old_item(&db, &rolled_back, "docs", "login", "Rollback login", field("password", "another-fixture-password"));
        drop(rolled_back);
        db.move_legacy_vault(migrate).unwrap();
        assert_eq!(store.list("docs").unwrap().len(), 2);
        let response = with_service(&store, |client| {
            ask(client, Call::Read { tree: "docs".into(), item: "login".into(), field: Some("password".into()), reported_actor: "kim".into(), use_for: FieldUse::Fill }).unwrap()
        });
        assert!(matches!(response, Reply::Read(item) if item.fields[0].value == "fixture-password"));
    }

    #[test]
    fn a_corrupt_row_leaves_the_old_store_intact_and_the_service_publishes_nothing() {
        let test = scratch();
        let old = test.join("old");
        let db = Db::open(old.join("armada.db")).unwrap();
        let crypto = VaultCrypto::open(&old).unwrap();
        old_item(&db, &crypto, "a", "valid", "Test login", field("password", "fixture-password"));
        db.upsert_vault_item("invalid", "z", "Broken row", "LOGIN", None, None, None, &[], b"bad ciphertext", ("dana", None)).unwrap();
        let store = VaultStore::open(&test.join("new")).unwrap();
        assert!(db.move_legacy_vault(|key, rows| with_service(&store, |client| move_legacy(client, key, rows))).is_err());
        assert!(db.get_vault_item("a", "valid").is_ok());
        assert!(db.get_vault_item("z", "invalid").is_ok());
        assert!(old.join(KEY_FILE).is_file());
        assert!(store.list("a").unwrap().is_empty());
        assert!(store.list("z").unwrap().is_empty());
    }

    #[test]
    fn the_vault_refuses_a_move_that_exceeds_its_byte_budget_before_reading_the_body() {
        let test = scratch();
        let old = test.join("old");
        let db = Db::open(old.join("armada.db")).unwrap();
        old_item(&db, &VaultCrypto::open(&old).unwrap(), "docs", "fixture", "Test login", field("password", "fixture-password"));
        let row = db.get_vault_item("docs", "fixture").unwrap();
        let store = VaultStore::open(&test.join("new")).unwrap();
        let (mut client, server) = UnixStream::pair().unwrap();
        const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(15);
        client.set_read_timeout(Some(HANG_GUARD)).unwrap();
        server.set_read_timeout(Some(HANG_GUARD)).unwrap();
        let limit = 32 + 4 + serde_json::to_vec(&row).unwrap().len() + 4;
        std::thread::scope(|scope| {
            let server = scope.spawn(|| serve_with_move_limit(&store, server, limit));
            write_frame(&mut client, &Message { version: VERSION, request: Call::Move { rows: 2 } }).unwrap();
            client.write_all(&*VaultCrypto::load_key(&old).unwrap()).unwrap();
            write_frame(&mut client, &row).unwrap();
            // The header exceeds the remaining budget by one byte. Keep its body so that a
            // reply proves the server checked the length before trying to read that byte.
            client.write_all(&1u32.to_be_bytes()).unwrap();
            let answer: Reply = read_frame(&mut client).unwrap();
            assert!(matches!(answer, Reply::Refused { message, .. } if message == "The old Vault exceeds the byte limit for a move."));
            server.join().unwrap().unwrap();
        });
        assert!(store.list("docs").unwrap().is_empty());
    }

    #[test]
    fn a_reader_that_prevents_wal_cleanup_keeps_the_old_key_until_the_next_start() {
        let test = scratch();
        let old = test.join("old");
        let db_path = old.join("armada.db");
        let db = Db::open(&db_path).unwrap();
        old_item(&db, &VaultCrypto::open(&old).unwrap(), "docs", "login", "Test login", field("password", "fixture-password"));
        let store = VaultStore::open(&test.join("new")).unwrap();

        let mut reader = rusqlite::Connection::open(&db_path).unwrap();
        let reading = reader.transaction().unwrap();
        let before: i64 = reading.query_row("SELECT COUNT(*) FROM vault_items", [], |r| r.get(0)).unwrap();
        assert_eq!(before, 1);
        assert!(db.move_legacy_vault(|key, rows| with_service(&store, |client| move_legacy(client, key, rows))).is_err());
        assert!(db.list_vault_items("docs").unwrap().is_empty());
        assert!(old.join(KEY_FILE).is_file());
        assert_eq!(store.list("docs").unwrap().len(), 1);

        drop(reading);
        drop(reader);
        drop(db);
        Db::open(db_path).unwrap().move_legacy_vault(|_, _| panic!("a source with a committed receipt must resume cleanup without sending the key again")).unwrap();
        assert!(!old.join(KEY_FILE).exists());
    }

    #[test]
    fn an_ssh_key_signs_after_a_move_and_no_read_returns_the_key() {
        let test = scratch();
        let old = test.join("old");
        let new = test.join("new");
        let db = Db::open(old.join("armada.db")).unwrap();
        let pem = ssh_pem();
        old_item(&db, &VaultCrypto::open(&old).unwrap(), "site", "deploy", "Test SSH key", field("private_key", &pem));
        let store = VaultStore::open(&new).unwrap();
        db.move_legacy_vault(|key, rows| with_service(&store, |client| move_legacy(client, key, rows))).unwrap();

        let key = olo_ssh_sign::private_key(&pem).unwrap();
        let blob = olo_ssh_sign::public_blob(&key).unwrap();
        let data = b"test SSH request";
        let expect = olo_ssh_sign::sign(&key, data, 0).unwrap();
        let sign = Call::SshSign { tree: "site".into(), item: "deploy".into(), blob, data: data.to_vec(), flags: 0, reported_actor: "kim".into() };
        assert!(matches!(with_service(&store, |client| ask(client, sign).unwrap()), Reply::Signature(s) if s == expect));
        let read = Call::Read { tree: "site".into(), item: "deploy".into(), field: None, reported_actor: "kim".into(), use_for: FieldUse::Read };
        let result = with_service(&store, |client| ask(client, read).unwrap());
        assert!(matches!(result, Reply::Read(item) if item.fields.len() == 1 && item.fields[0].key == "private_key_public" && item.fields[0].value.starts_with("ssh-ed25519 ")));

        let audit = rusqlite::Connection::open(new.join("vault.db")).unwrap();
        let mut rows = audit.prepare("SELECT operation, tree, reported_actor, item, field FROM audit ORDER BY seq").unwrap();
        let events = rows.query_map([], |r| Ok([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?])).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert_eq!(events, [["ssh_sign", "site", "kim", "deploy", "private_key"], ["read", "site", "kim", "deploy", "private_key_public"]]);
    }
}
