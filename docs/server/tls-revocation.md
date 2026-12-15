# TLS: проверка отзыва сертификатов (OCSP/CRL)

## Политика

- TLS-стек `silent-tls` работает на `rustls 0.23` и `rustls-webpki 0.103`.
- **По умолчанию отзыв не проверяется**: `RevocationPolicy::Unchecked`. Это явное значение по умолчанию, а не скрытая «защита»: CRL и OCSP-ответы не загружаются и не проверяются.
- **OCSP не поддерживается.** `RevocationPolicy::RequireOcsp` существует только для явного отказа: попытка включить его возвращает `TlsError::Revocation` на этапе настройки. OCSP stapling, загрузка OCSP-ответов и сетевая проверка OCSP отсутствуют.
- **CRL поддерживается** через встроенный верификатор `rustls-webpki`:
  - на сервере (`TlsAcceptor`) — для клиентских сертификатов при mTLS;
  - на клиенте (`TlsConnector`) — для серверного сертификата.
- При `RevocationPolicy::RequireCrl`:
  - проверяется вся цепочка до доверенного корня, кроме самого корня (end-entity и промежуточные сертификаты);
  - отсутствие подходящего CRL, неизвестный статус сертификата, просроченный `nextUpdate` (`enforce_revocation_expiration`) и отозванный сертификат завершают handshake ошибкой;
  - пустой набор CRL, битый CRL, отсутствие mTLS на сервере или `TlsConnector::insecure_for_tests()` дают `TlsError::Revocation` и не приводят к тихому пропуску проверки.

## Публичный API

```rust
use silent_tls::{RevocationPolicy, TlsAcceptor, TlsConnector};

let acceptor = TlsAcceptor::from_pem_file("server.crt", "server.key")?
    .with_client_auth(client_ca_pem, silent_tls::ClientAuth::Required)?
    .with_crls_pem(client_crl_pem)?
    .revocation_policy(RevocationPolicy::RequireCrl)?;
assert_eq!(acceptor.revocation(), RevocationPolicy::RequireCrl);

let connector = TlsConnector::from_der([root_ca_der])?
    .with_crls_pem(server_crl_pem)?
    .revocation_policy(RevocationPolicy::RequireCrl)?;
assert_eq!(connector.revocation(), RevocationPolicy::RequireCrl);
```

- `RevocationPolicy`: `Unchecked` (по умолчанию), `RequireCrl`, `RequireOcsp` (отклоняется с `TlsError::Revocation`).
- `TlsAcceptor` и `TlsConnector`:
  - `revocation()` — текущая политика;
  - `revocation_policy(policy)` — переключение политики;
  - `with_crls(iter)` — заменить CRL на переданные DER-списки (`CertificateRevocationListDer`);
  - `with_crls_pem(pem)` — разобрать PEM с одной или несколькими CRL (`X509 CRL`), вернуть ошибку для пустого/битого PEM;
  - `crl_store(store)` — подключить источник `Arc<dyn CrlStore>`.
- `load_crls_pem(pem)` — публичный разбор PEM в список DER CRL.
- `CrlStore` — трейт `Debug + Send + Sync` с методом `crls() -> Vec<CertificateRevocationListDer<'static>>`.
- `MemoryCrlStore` — потокобезопасное хранилище CRL в памяти с `replace(...)` и `is_empty()`.

### Обновление CRL

При `RequireCrl` конфигурация верификатора строится заново для каждого handshake/подключения из текущего снимка `CrlStore`. Поэтому замена списка в `MemoryCrlStore` (или собственном `CrlStore`) подхватывается следующими handshake без пересоздания `TlsAcceptor`/`TlsConnector`. Если CRL не обновлять, после `nextUpdate` handshake начнёт отклоняться.

## Ограничения

- Нет загрузки CRL по сети и OCSP; ответственность за доставку актуальных CRL и контроль `nextUpdate` лежит на приложении/эксплуатации.
- Не поддерживаются delta CRL и indirect CRL (ограничение `rustls-webpki`).
- На сервере `RequireCrl` имеет смысл только при включённом mTLS (`ClientAuth::Optional` или `ClientAuth::Required`); без запроса клиентского сертификата включать политику нельзя — `accept()` вернёт `TlsError::Revocation`.
- `TlsConnector::insecure_for_tests()` несовместим с `RequireCrl`.
- Проверка отзыва выполняется только на TLS-уровне; уже установленные соединения не разрываются при отзыве. Для немедленного отзыва используйте короткоживущие сертификаты, ротацию и мониторинг PKI/CRL, а также прикладные проверки при необходимости.
- `RevocationPolicy::Unchecked` остаётся поведением по умолчанию для обратной совместимости; явно включайте `RequireCrl` там, где требуется проверка отзыва, и не полагайтесь на неё там, где CRL не настроены.
