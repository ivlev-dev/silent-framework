use rcgen::{
    date_time_ymd, BasicConstraints, CertificateParams, CertificateRevocationList,
    CertificateRevocationListParams, CertifiedIssuer, DnType, IsCa, KeyPair, KeyUsagePurpose,
    RevocationReason, RevokedCertParams, SerialNumber,
};
use silent_tls::{
    load_crls_pem, ClientAuth, MemoryCrlStore, RevocationPolicy, TlsAcceptor, TlsClientSession,
    TlsConnector, TlsError, TlsSession,
};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

const IO_TIMEOUT: Duration = Duration::from_secs(10);

struct TestCa {
    issuer: CertifiedIssuer<'static, KeyPair>,
    pem: String,
    der: rustls::pki_types::CertificateDer<'static>,
}

impl TestCa {
    fn new(common_name: &str) -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate().unwrap();
        let issuer = CertifiedIssuer::self_signed(params, key).unwrap();
        let pem = issuer.pem();
        let der = issuer.der().clone();
        Self { issuer, pem, der }
    }

    fn issue_server(&self, serial: u64) -> (String, String) {
        let mut params = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
        params
            .distinguished_name
            .push(DnType::CommonName, "silent-tls-server");
        params.serial_number = Some(SerialNumber::from(serial));
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let key = KeyPair::generate().unwrap();
        let certificate = params.signed_by(&key, &*self.issuer).unwrap();
        (certificate.pem(), key.serialize_pem())
    }

    fn issue_client(&self, serial: u64) -> (String, String) {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params
            .distinguished_name
            .push(DnType::CommonName, "silent-tls-client");
        params.serial_number = Some(SerialNumber::from(serial));
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ClientAuth];
        let key = KeyPair::generate().unwrap();
        let certificate = params.signed_by(&key, &*self.issuer).unwrap();
        (certificate.pem(), key.serialize_pem())
    }

    fn crl_range(
        &self,
        revoked_serial: Option<u64>,
        this_update: (i32, u8, u8),
        next_update: (i32, u8, u8),
        crl_number: u64,
    ) -> CertificateRevocationList {
        let revoked_certs = revoked_serial
            .map(|serial| RevokedCertParams {
                serial_number: SerialNumber::from(serial),
                revocation_time: date_time_ymd(this_update.0, this_update.1, this_update.2),
                reason_code: Some(RevocationReason::KeyCompromise),
                invalidity_date: None,
            })
            .into_iter()
            .collect();
        CertificateRevocationListParams {
            this_update: date_time_ymd(this_update.0, this_update.1, this_update.2),
            next_update: date_time_ymd(next_update.0, next_update.1, next_update.2),
            crl_number: SerialNumber::from(crl_number),
            issuing_distribution_point: None,
            revoked_certs,
            key_identifier_method: rcgen::KeyIdMethod::Sha256,
        }
        .signed_by(&*self.issuer)
        .unwrap()
    }

    fn valid_crl(&self, revoked_serial: Option<u64>) -> CertificateRevocationList {
        self.crl_range(revoked_serial, (2025, 1, 1), (2035, 1, 1), 1)
    }

    fn expired_crl(&self, revoked_serial: Option<u64>) -> CertificateRevocationList {
        self.crl_range(revoked_serial, (2019, 1, 1), (2020, 1, 1), 1)
    }
}

fn server_acceptor(credentials: &(String, String)) -> TlsAcceptor {
    TlsAcceptor::from_pem(credentials.0.as_bytes(), credentials.1.as_bytes()).unwrap()
}

fn client_connector(ca: &TestCa, credentials: Option<&(String, String)>) -> TlsConnector {
    let connector = TlsConnector::from_der([ca.der.clone()]).unwrap();
    match credentials {
        Some(credentials) => connector
            .with_client_auth(credentials.0.as_bytes(), credentials.1.as_bytes())
            .unwrap(),
        None => connector,
    }
}

fn spawn_server(
    acceptor: TlsAcceptor,
    handler: impl FnOnce(&mut TlsSession, &mut TcpStream) + Send + 'static,
) -> (u16, JoinHandle<Option<TlsError>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let thread = std::thread::spawn(move || -> Option<TlsError> {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
        let mut session = match acceptor.accept() {
            Ok(session) => session,
            Err(error) => return Some(error),
        };
        if let Err(error) = server_handshake(&mut session, &mut stream) {
            flush_server(&mut session, &mut stream).ok();
            return Some(error);
        }
        handler(&mut session, &mut stream);
        None
    });
    (port, thread)
}

fn flush_server(session: &mut TlsSession, stream: &mut TcpStream) -> io::Result<()> {
    loop {
        let output = session.take_output();
        if output.is_empty() {
            return Ok(());
        }
        stream.write_all(&output)?;
        stream.flush()?;
    }
}

fn server_handshake(session: &mut TlsSession, stream: &mut TcpStream) -> Result<(), TlsError> {
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        flush_server(session, stream)?;
        if !session.is_handshaking() {
            return Ok(());
        }
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            session.feed_eof()?;
            flush_server(session, stream)?;
            return if session.is_handshaking() {
                Err(TlsError::HandshakeIncomplete)
            } else {
                Ok(())
            };
        }
        if let Err(error) = session.feed(&buffer[..read]) {
            flush_server(session, stream).ok();
            return Err(error);
        }
    }
}

fn connect(
    connector: &TlsConnector,
    port: u16,
    server_name: &str,
) -> Result<(TlsClientSession, TcpStream), TlsError> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let mut session = connector.connect(server_name)?;
    session.handshake_blocking(&mut stream)?;
    Ok((session, stream))
}

fn client_side_rejected(error: &TlsError) -> bool {
    matches!(error, TlsError::Rustls(_))
}

fn server_side_rejected(error: &TlsError) -> bool {
    matches!(error, TlsError::ClientCertificate(_))
}

#[test]
fn default_policy_is_explicitly_unchecked() {
    let server = TestCa::new("silent-tls-server-ca");
    let credentials = server.issue_server(1);
    let acceptor = server_acceptor(&credentials);
    assert_eq!(acceptor.revocation(), RevocationPolicy::Unchecked);

    let connector = client_connector(&server, None);
    assert_eq!(connector.revocation(), RevocationPolicy::Unchecked);
}

#[test]
fn ocsp_policy_is_rejected_on_both_sides() {
    let server = TestCa::new("silent-tls-server-ca");
    let credentials = server.issue_server(1);
    let error = server_acceptor(&credentials)
        .revocation_policy(RevocationPolicy::RequireOcsp)
        .unwrap_err();
    assert!(matches!(error, TlsError::Revocation(_)));

    let error = client_connector(&server, None)
        .revocation_policy(RevocationPolicy::RequireOcsp)
        .unwrap_err();
    assert!(matches!(error, TlsError::Revocation(_)));
}

#[test]
fn require_crl_without_client_auth_is_rejected() {
    let server = TestCa::new("silent-tls-server-ca");
    let credentials = server.issue_server(1);
    let crl = server.valid_crl(None);
    let acceptor = server_acceptor(&credentials)
        .with_crls([crl.der().clone()])
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();
    assert_eq!(acceptor.revocation(), RevocationPolicy::RequireCrl);
    let error = acceptor.accept().expect_err("без mTLS должен быть отказ");
    assert!(matches!(error, TlsError::Revocation(_)));
}

#[test]
fn acceptor_default_policy_does_not_check_revocation() {
    let server = TestCa::new("silent-tls-server-ca");
    let credentials = server.issue_server(1);
    let client_ca = TestCa::new("silent-tls-client-ca");
    let client_credentials = client_ca.issue_client(7);
    let crl = client_ca.valid_crl(Some(7));

    let acceptor = server_acceptor(&credentials)
        .with_client_auth(client_ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap()
        .with_crls([crl.der().clone()]);
    assert_eq!(acceptor.revocation(), RevocationPolicy::Unchecked);

    let (port, server_thread) = spawn_server(acceptor, |session, _| {
        assert!(session.peer_verified());
    });
    let connector = client_connector(&server, Some(&client_credentials));
    let (_client, _stream) = connect(&connector, port, "localhost").unwrap();
    assert!(server_thread.join().unwrap().is_none());
}

#[test]
fn acceptor_require_crl_accepts_non_revoked_client() {
    let server = TestCa::new("silent-tls-server-ca");
    let credentials = server.issue_server(1);
    let client_ca = TestCa::new("silent-tls-client-ca");
    let client_credentials = client_ca.issue_client(10);
    let crl = client_ca.valid_crl(Some(99));

    let acceptor = server_acceptor(&credentials)
        .with_client_auth(client_ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap()
        .with_crls([crl.der().clone()])
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();

    let (port, server_thread) = spawn_server(acceptor, |session, _| {
        assert!(session.peer_verified());
    });
    let connector = client_connector(&server, Some(&client_credentials));
    let (_client, _stream) = connect(&connector, port, "localhost").unwrap();
    assert!(server_thread.join().unwrap().is_none());
}

#[test]
fn acceptor_require_crl_rejects_revoked_client() {
    let server = TestCa::new("silent-tls-server-ca");
    let credentials = server.issue_server(1);
    let client_ca = TestCa::new("silent-tls-client-ca");
    let client_credentials = client_ca.issue_client(11);
    let crl = client_ca.valid_crl(Some(11));

    let acceptor = server_acceptor(&credentials)
        .with_client_auth(client_ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap()
        .with_crls([crl.der().clone()])
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();

    let (port, server_thread) =
        spawn_server(acceptor, |_, _| panic!("handler не должен вызываться"));
    let connector = client_connector(&server, Some(&client_credentials));
    match connect(&connector, port, "localhost") {
        Ok((mut client, mut stream)) => {
            let mut buffer = [0_u8; 16];
            let error = client
                .read_blocking(&mut stream, &mut buffer)
                .expect_err("сервер должен отклонить отозванный сертификат");
            assert!(client_side_rejected(&error) || matches!(error, TlsError::Io(_)));
        }
        Err(error) => assert!(client_side_rejected(&error) || matches!(error, TlsError::Io(_))),
    }
    let server_error = server_thread
        .join()
        .unwrap()
        .expect("сервер должен вернуть ошибку");
    assert!(
        server_side_rejected(&server_error),
        "неожиданная ошибка: {server_error:?}"
    );
}

#[test]
fn acceptor_require_crl_rejects_missing_and_empty_crl() {
    let server = TestCa::new("silent-tls-server-ca");
    let credentials = server.issue_server(1);
    let client_ca = TestCa::new("silent-tls-client-ca");

    let acceptor = server_acceptor(&credentials)
        .with_client_auth(client_ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap()
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();
    let error = acceptor.accept().expect_err("без CRL должен быть отказ");
    assert!(matches!(error, TlsError::Revocation(_)));

    let acceptor = server_acceptor(&credentials)
        .with_client_auth(client_ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap()
        .with_crls(Vec::new())
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();
    let error = acceptor.accept().expect_err("пустой CRL должен быть отказ");
    assert!(matches!(error, TlsError::Revocation(_)));
}

#[test]
fn acceptor_require_crl_rejects_expired_foreign_and_malformed_crl() {
    let server = TestCa::new("silent-tls-server-ca");
    let credentials = server.issue_server(1);
    let client_ca = TestCa::new("silent-tls-client-ca");
    let foreign_ca = TestCa::new("silent-tls-foreign-ca");
    let client_credentials = client_ca.issue_client(12);

    let expired = client_ca.expired_crl(None);
    let acceptor = server_acceptor(&credentials)
        .with_client_auth(client_ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap()
        .with_crls([expired.der().clone()])
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();
    let (port, server_thread) =
        spawn_server(acceptor, |_, _| panic!("handler не должен вызываться"));
    let connector = client_connector(&server, Some(&client_credentials));
    let _ = connect(&connector, port, "localhost");
    let error = server_thread
        .join()
        .unwrap()
        .expect("просроченный CRL должен быть отказом");
    assert!(
        server_side_rejected(&error),
        "неожиданная ошибка: {error:?}"
    );

    let foreign = foreign_ca.valid_crl(None);
    let acceptor = server_acceptor(&credentials)
        .with_client_auth(client_ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap()
        .with_crls([foreign.der().clone()])
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();
    let (port, server_thread) =
        spawn_server(acceptor, |_, _| panic!("handler не должен вызываться"));
    let connector = client_connector(&server, Some(&client_credentials));
    let _ = connect(&connector, port, "localhost");
    let error = server_thread
        .join()
        .unwrap()
        .expect("чужой CRL должен быть отказом");
    assert!(
        server_side_rejected(&error),
        "неожиданная ошибка: {error:?}"
    );

    let malformed = rustls::pki_types::CertificateRevocationListDer::from(vec![0xff, 0x00]);
    let acceptor = server_acceptor(&credentials)
        .with_client_auth(client_ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap()
        .with_crls([malformed])
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();
    let error = acceptor
        .accept()
        .expect_err("битый CRL должен быть отказом");
    assert!(matches!(error, TlsError::Revocation(_)));
}

#[test]
fn acceptor_crl_store_updates_are_picked_up() {
    let server = TestCa::new("silent-tls-server-ca");
    let credentials = server.issue_server(1);
    let client_ca = TestCa::new("silent-tls-client-ca");
    let client_credentials = client_ca.issue_client(13);
    let store = Arc::new(MemoryCrlStore::new([client_ca
        .valid_crl(Some(77))
        .der()
        .clone()]));

    let acceptor = server_acceptor(&credentials)
        .with_client_auth(client_ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap()
        .crl_store(store.clone())
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();

    let (port, server_thread) = spawn_server(acceptor.clone(), |session, _| {
        assert!(session.peer_verified());
    });
    let connector = client_connector(&server, Some(&client_credentials));
    let (_client, _stream) = connect(&connector, port, "localhost").unwrap();
    assert!(server_thread.join().unwrap().is_none());

    store.replace([client_ca.valid_crl(Some(13)).der().clone()]);

    let (port, server_thread) =
        spawn_server(acceptor, |_, _| panic!("handler не должен вызываться"));
    let _ = connect(&connector, port, "localhost");
    let error = server_thread
        .join()
        .unwrap()
        .expect("обновлённый CRL должен отзывать клиента");
    assert!(
        server_side_rejected(&error),
        "неожиданная ошибка: {error:?}"
    );
}

#[test]
fn crl_pem_loading_works_and_rejects_empty_pem() {
    let ca = TestCa::new("silent-tls-ca");
    let crl = ca.valid_crl(None);
    let pem = crl.pem().unwrap();
    let loaded = load_crls_pem(pem.as_bytes()).unwrap();
    assert_eq!(loaded.len(), 1);

    let error = load_crls_pem(b"").unwrap_err();
    assert!(matches!(error, TlsError::Revocation(_)));

    let server = TestCa::new("silent-tls-server-ca");
    let credentials = server.issue_server(1);
    let client_ca = TestCa::new("silent-tls-client-ca");
    let client_credentials = client_ca.issue_client(20);
    let client_crl_pem = client_ca.valid_crl(Some(21)).pem().unwrap();
    let acceptor = server_acceptor(&credentials)
        .with_client_auth(client_ca.pem.as_bytes(), ClientAuth::Required)
        .unwrap()
        .with_crls_pem(client_crl_pem.as_bytes())
        .unwrap()
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();
    let (port, server_thread) = spawn_server(acceptor, |session, _| {
        assert!(session.peer_verified());
    });
    let connector = client_connector(&server, Some(&client_credentials));
    let (_client, _stream) = connect(&connector, port, "localhost").unwrap();
    assert!(server_thread.join().unwrap().is_none());
}

#[test]
fn connector_require_crl_accepts_non_revoked_server() {
    let ca = TestCa::new("silent-tls-server-ca");
    let credentials = ca.issue_server(30);
    let crl = ca.valid_crl(Some(31));

    let acceptor = server_acceptor(&credentials);
    let (port, server_thread) = spawn_server(acceptor, |_, _| {});
    let connector = client_connector(&ca, None)
        .with_crls([crl.der().clone()])
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();
    let (_client, _stream) = connect(&connector, port, "localhost").unwrap();
    assert!(server_thread.join().unwrap().is_none());
}

#[test]
fn connector_require_crl_rejects_revoked_server() {
    let ca = TestCa::new("silent-tls-server-ca");
    let credentials = ca.issue_server(32);
    let crl = ca.valid_crl(Some(32));

    let acceptor = server_acceptor(&credentials);
    let (port, server_thread) = spawn_server(acceptor, |_, _| {});
    let connector = client_connector(&ca, None)
        .with_crls([crl.der().clone()])
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();
    let error = match connect(&connector, port, "localhost") {
        Ok((mut client, mut stream)) => {
            let mut buffer = [0_u8; 16];
            client
                .read_blocking(&mut stream, &mut buffer)
                .err()
                .unwrap_or(TlsError::HandshakeIncomplete)
        }
        Err(error) => error,
    };
    assert!(
        client_side_rejected(&error),
        "неожиданная ошибка: {error:?}"
    );
    let _ = server_thread.join();
}

#[test]
fn connector_require_crl_rejects_expired_foreign_and_malformed_crl() {
    let ca = TestCa::new("silent-tls-server-ca");
    let foreign_ca = TestCa::new("silent-tls-foreign-ca");
    let credentials = ca.issue_server(33);
    let malformed = rustls::pki_types::CertificateRevocationListDer::from(vec![0x30, 0x00]);

    let cases = [
        ca.expired_crl(None).der().clone(),
        foreign_ca.valid_crl(None).der().clone(),
        malformed,
    ];
    for crl in cases {
        let acceptor = server_acceptor(&credentials);
        let (port, server_thread) = spawn_server(acceptor, |_, _| {});
        let connector = client_connector(&ca, None)
            .with_crls([crl])
            .revocation_policy(RevocationPolicy::RequireCrl)
            .unwrap();
        let error = connector
            .connect("localhost")
            .err()
            .or_else(|| connect(&connector, port, "localhost").err())
            .expect("CRL должен быть отклонён");
        assert!(
            matches!(error, TlsError::Revocation(_) | TlsError::Rustls(_)),
            "неожиданная ошибка: {error:?}"
        );
        drop(TcpStream::connect(("127.0.0.1", port)));
        let _ = server_thread.join();
    }
}

#[test]
fn connector_require_crl_without_crl_or_roots_is_rejected() {
    let ca = TestCa::new("silent-tls-server-ca");
    let connector = client_connector(&ca, None)
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();
    let error = connector
        .connect("localhost")
        .expect_err("без CRL должен быть отказ");
    assert!(matches!(error, TlsError::Revocation(_)));

    let error = TlsConnector::insecure_for_tests()
        .with_crls([ca.valid_crl(None).der().clone()])
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap()
        .connect("localhost")
        .expect_err("insecure несовместим с RequireCrl");
    assert!(matches!(error, TlsError::Revocation(_)));
}

#[test]
fn connector_crl_store_updates_are_picked_up() {
    let ca = TestCa::new("silent-tls-server-ca");
    let credentials = ca.issue_server(40);
    let store = Arc::new(MemoryCrlStore::new([ca.valid_crl(Some(41)).der().clone()]));
    let connector = client_connector(&ca, None)
        .crl_store(store.clone())
        .revocation_policy(RevocationPolicy::RequireCrl)
        .unwrap();

    let (port, server_thread) = spawn_server(server_acceptor(&credentials), |_, _| {});
    let (_client, _stream) = connect(&connector, port, "localhost").unwrap();
    assert!(server_thread.join().unwrap().is_none());

    store.replace([ca.valid_crl(Some(40)).der().clone()]);
    let (port, server_thread) = spawn_server(server_acceptor(&credentials), |_, _| {});
    let error = match connect(&connector, port, "localhost") {
        Ok((mut client, mut stream)) => {
            let mut buffer = [0_u8; 16];
            client
                .read_blocking(&mut stream, &mut buffer)
                .err()
                .unwrap_or(TlsError::HandshakeIncomplete)
        }
        Err(error) => error,
    };
    assert!(
        client_side_rejected(&error),
        "неожиданная ошибка: {error:?}"
    );
    let _ = server_thread.join();
}
