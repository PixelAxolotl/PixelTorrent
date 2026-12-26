//! The country database built into the program.

use pixeltorrent::geoip::GeoIp;

fn code(db: &GeoIp, ip: &str) -> Option<String> {
    db.country_code(ip.parse().unwrap())
}

#[test]
fn built_in_database_knows_public_addresses() {
    let db = GeoIp::bundled().unwrap();
    assert_eq!(code(&db, "8.8.8.8").as_deref(), Some("US"));
    assert_eq!(code(&db, "2001:660:3000::1").as_deref(), Some("FR"));
    assert_eq!(code(&db, "192.168.1.1"), None);
    assert_eq!(code(&db, "127.0.0.1"), None);
}

#[test]
fn empty_path_uses_the_built_in_database() {
    let (db, file_error) = GeoIp::load("  ");
    assert!(file_error.is_none());
    assert_eq!(code(&db.unwrap(), "8.8.8.8").as_deref(), Some("US"));
}

#[test]
fn unreadable_file_falls_back_to_the_built_in_database() {
    let (db, file_error) = GeoIp::load("no-such-file.mmdb");
    assert!(file_error.is_some());
    assert_eq!(code(&db.unwrap(), "8.8.8.8").as_deref(), Some("US"));
}
