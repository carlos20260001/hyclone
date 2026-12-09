//! The generated table against what the C++ compiler sees
//! (`tests/fixtures/servercalls.txt`, written by `xtask/run.sh fixtures`).

use hyclone_proto::{
    MAX_ARGS, REQUEST_SIZE, Request, SERVERCALLS, ServercallId, decode_reply, encode_reply,
};

const FIXTURE: &str = include_str!("fixtures/servercalls.txt");

#[test]
fn table_matches_the_cpp_side() {
    let lines: Vec<&str> = FIXTURE.lines().collect();
    assert_eq!(lines.len(), SERVERCALLS.len(), "number of servercalls");
    for (line, info) in lines.iter().zip(SERVERCALLS) {
        let mut fields = line.splitn(4, ' ');
        let id: u32 = fields.next().unwrap().parse().unwrap();
        let name = fields.next().unwrap();
        let arity: usize = fields.next().unwrap().parse().unwrap();
        let types: Vec<&str> = fields
            .next()
            .unwrap_or("")
            .split(';')
            .filter(|t| !t.is_empty())
            .collect();
        assert_eq!(id, info.id, "{line}");
        assert_eq!(name, info.name, "{line}");
        assert_eq!(arity, info.arg_types.len(), "{line}");
        assert_eq!(types, info.arg_types, "{line}");
    }
}

#[test]
fn ids_round_trip() {
    for info in SERVERCALLS {
        let call = ServercallId::from_raw(i64::from(info.id)).expect("every table id is a call");
        assert_eq!(call.info(), info);
    }
    assert_eq!(ServercallId::COUNT, SERVERCALLS.len());
    assert_eq!(ServercallId::from_raw(-1), None);
    assert_eq!(
        ServercallId::from_raw(i64::try_from(SERVERCALLS.len()).unwrap()),
        None
    );
}

#[test]
fn calls_phase_one_relies_on() {
    assert_eq!(ServercallId::Connect as u32, 0);
    assert_eq!(ServercallId::Connect.info().arg_types.len(), MAX_ARGS);
    assert_eq!(ServercallId::RequestAck.info().arg_types, ["int", "int"]);
    let pid = ServercallId::GetServerPid.info();
    assert_eq!(pid.name, "get_server_pid");
    assert!(pid.arg_types.is_empty());
}

#[test]
fn wire_format() {
    let request = Request::new(ServercallId::GetThreadInfo, [7, 0x7fff_0000, 0, 0, 0, -1]);
    let bytes = request.encode();
    assert_eq!(bytes.len(), REQUEST_SIZE);
    assert_eq!(
        &bytes[..8],
        &(ServercallId::GetThreadInfo as i64).to_ne_bytes()
    );
    assert_eq!(&bytes[48..56], &(-1i64).to_ne_bytes());
    assert_eq!(Request::decode(&bytes), request);
    assert_eq!(
        Request::decode(&bytes).call(),
        Some(ServercallId::GetThreadInfo)
    );

    let unknown = Request {
        id: 10_000,
        args: [0; MAX_ARGS],
    };
    assert_eq!(Request::decode(&unknown.encode()).call(), None);

    assert_eq!(
        decode_reply(encode_reply(i64::from(i32::MIN) + 15)),
        -2_147_483_633
    );
}
