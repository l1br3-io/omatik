use rusqlite::Connection;

fn main() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE events (id INTEGER PRIMARY KEY, kind TEXT, at INTEGER);
         INSERT INTO events (kind, at) VALUES ('turn_start', 1), ('tool_call', 2);",
    )
    .unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
        .unwrap();
    println!("events={n}");
}
