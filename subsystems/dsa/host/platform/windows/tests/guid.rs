use dsa_host_windows::guid::Guid;

const ID: Guid = Guid::new(
    0xe0e1_6197,
    0xdd56,
    0x4a10,
    [0x91, 0x95, 0x5e, 0xe7, 0xa1, 0x55, 0xa8, 0x38],
);

#[test]
fn pr1_guids_round_trip_through_text() {
    for (guid, text) in [
        (ID, "e0e16197-dd56-4a10-9195-5ee7a155a838"),
        (
            Guid::new(0, 0, 0, [0; 8]),
            "00000000-0000-0000-0000-000000000000",
        ),
    ] {
        assert_eq!(guid.to_string(), text);
        assert_eq!(text.parse::<Guid>(), Ok(guid));
    }
}

#[test]
fn pr1_guids_parse_with_braces_and_any_case() {
    let parsed: Guid = "{E0E16197-DD56-4A10-9195-5EE7A155A838}".parse().unwrap();
    assert_eq!(parsed, ID);
}

#[test]
fn pr1_malformed_guids_are_rejected() {
    for text in [
        "",
        "e0e16197",
        "e0e16197-dd56-4a10-9195-5ee7a155a83",
        "g0e16197-dd56-4a10-9195-5ee7a155a838",
        "e0e16197dd564a1091955ee7a155a838",
    ] {
        assert!(text.parse::<Guid>().is_err(), "{text:?} should not parse");
    }
}
