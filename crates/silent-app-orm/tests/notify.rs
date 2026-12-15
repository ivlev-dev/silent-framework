use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream as StdStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use silent_app_orm::postgres::{
    Notification, NotificationSubscription, NotifyHubConfig, NotifyHubError, OverflowPolicy,
    PgConfig, PgError, PgListener, PgNotifyHub,
};
use silent_io::Runtime;

trait RuntimeExt {
    fn run<F: std::future::Future>(&self, future: F) -> F::Output;
}

impl RuntimeExt for Runtime {
    fn run<F: std::future::Future>(&self, future: F) -> F::Output {
        match self.block_on(future) {
            Ok(output) => output,
            Err(error) => panic!("runtime error: {error}"),
        }
    }
}

fn notification(channel: &str, payload: &str) -> Notification {
    Notification {
        process_id: 1,
        channel: channel.to_owned(),
        payload: payload.to_owned(),
    }
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn hub_and_subscription_are_send_and_sync() {
    assert_send_sync::<PgNotifyHub>();
    assert_send_sync::<NotificationSubscription>();
    assert_send_sync::<Notification>();
}

#[test]
fn dispatch_broadcasts_copies_to_multiple_subscribers() {
    let hub = PgNotifyHub::default();
    let first = hub.subscribe("events").unwrap();
    let second = hub.subscribe("events").unwrap();
    let other = hub.subscribe("other").unwrap();

    let delivered = hub.dispatch(notification("events", "hello")).unwrap();
    assert_eq!(delivered, 2);
    assert_eq!(first.try_recv(), Some(notification("events", "hello")));
    assert_eq!(second.try_recv(), Some(notification("events", "hello")));
    assert_eq!(other.try_recv(), None);
    assert_eq!(first.try_recv(), None);
    assert_eq!(hub.stats().dispatched, 1);
    assert_eq!(hub.stats().delivered, 2);
    assert_eq!(hub.stats().dropped, 0);
}

#[test]
fn subscribe_many_routes_each_channel_only_to_its_subscribers() {
    let hub = PgNotifyHub::default();
    let subscriptions = hub.subscribe_many(["alpha", "beta"]).unwrap();
    assert_eq!(subscriptions.len(), 2);
    assert_eq!(hub.subscriber_count(), 2);
    assert_eq!(hub.channel_count(), 2);

    assert_eq!(hub.dispatch(notification("alpha", "a1")).unwrap(), 1);
    assert_eq!(hub.dispatch(notification("beta", "b1")).unwrap(), 1);
    assert_eq!(hub.dispatch(notification("gamma", "g1")).unwrap(), 0);

    assert_eq!(subscriptions[0].try_recv().unwrap().payload, "a1");
    assert_eq!(subscriptions[1].try_recv().unwrap().payload, "b1");
    assert_eq!(subscriptions[0].try_recv(), None);
    assert_eq!(subscriptions[1].try_recv(), None);
    assert_eq!(hub.stats().dispatched, 3);
    assert_eq!(hub.stats().delivered, 2);
}

#[test]
fn wildcard_subscription_receives_all_channels() {
    let hub = PgNotifyHub::default();
    let wildcard = hub.subscribe("*").unwrap();
    let events = hub.subscribe("events").unwrap();

    assert_eq!(hub.dispatch(notification("events", "one")).unwrap(), 2);
    assert_eq!(hub.dispatch(notification("other", "two")).unwrap(), 1);
    assert_eq!(wildcard.pending(), 2);
    assert_eq!(events.pending(), 1);
    assert_eq!(wildcard.try_recv().unwrap().payload, "one");
    assert_eq!(wildcard.try_recv().unwrap().payload, "two");
    assert_eq!(events.try_recv().unwrap().payload, "one");
}

#[test]
fn unsubscribe_completed_by_drop_releases_slots() {
    let config = NotifyHubConfig::default()
        .max_subscribers(1)
        .max_channels(1)
        .queue_capacity(4);
    let hub = PgNotifyHub::new(config);
    let subscription = hub.subscribe("events").unwrap();
    assert!(matches!(
        hub.subscribe("events"),
        Err(NotifyHubError::SubscriberLimit(1))
    ));

    subscription.unsubscribe();
    assert_eq!(hub.subscriber_count(), 0);
    assert_eq!(hub.channel_count(), 0);

    let next = hub.subscribe("events").unwrap();
    drop(next);
    assert_eq!(hub.subscriber_count(), 0);
    assert_eq!(hub.channel_count(), 0);
    assert_eq!(hub.stats().subscribers, 0);
}

#[test]
fn drop_oldest_keeps_newest_and_counts_dropped() {
    let config = NotifyHubConfig::default()
        .queue_capacity(2)
        .overflow(OverflowPolicy::DropOldest);
    let hub = PgNotifyHub::new(config);
    let subscription = hub.subscribe("events").unwrap();
    let observer = hub.subscribe("events").unwrap();

    for index in 0..5 {
        let payload = format!("m{index}");
        assert_eq!(hub.dispatch(notification("events", &payload)).unwrap(), 2);
    }

    assert_eq!(subscription.pending(), 2);
    assert_eq!(subscription.dropped(), 3);
    assert_eq!(subscription.try_recv().unwrap().payload, "m3");
    assert_eq!(subscription.try_recv().unwrap().payload, "m4");
    assert_eq!(subscription.try_recv(), None);
    assert_eq!(observer.dropped(), 3);
    assert_eq!(hub.stats().delivered, 10);
    assert_eq!(hub.stats().dropped, 6);
}

#[test]
fn drop_newest_keeps_oldest_and_counts_dropped() {
    let config = NotifyHubConfig::default()
        .queue_capacity(2)
        .overflow(OverflowPolicy::DropNewest);
    let hub = PgNotifyHub::new(config);
    let subscription = hub.subscribe("events").unwrap();

    assert_eq!(hub.dispatch(notification("events", "one")).unwrap(), 1);
    assert_eq!(hub.dispatch(notification("events", "two")).unwrap(), 1);
    assert_eq!(hub.dispatch(notification("events", "three")).unwrap(), 0);

    assert_eq!(subscription.pending(), 2);
    assert_eq!(subscription.dropped(), 1);
    assert_eq!(subscription.try_recv().unwrap().payload, "one");
    assert_eq!(subscription.try_recv().unwrap().payload, "two");
    assert_eq!(subscription.try_recv(), None);
    assert_eq!(hub.stats().delivered, 2);
    assert_eq!(hub.stats().dropped, 1);
}

#[test]
fn zero_queue_capacity_drops_everything_without_panic() {
    let config = NotifyHubConfig::default().queue_capacity(0);
    let hub = PgNotifyHub::new(config);
    let subscription = hub.subscribe("events").unwrap();
    assert_eq!(hub.dispatch(notification("events", "one")).unwrap(), 0);
    assert_eq!(subscription.try_recv(), None);
    assert_eq!(subscription.dropped(), 1);
    assert_eq!(hub.stats().delivered, 0);
    assert_eq!(hub.stats().dropped, 1);
}

#[test]
fn subscriber_and_channel_limits_reject_without_panic() {
    let config = NotifyHubConfig::default()
        .max_subscribers(2)
        .max_channels(1)
        .queue_capacity(2);
    let hub = PgNotifyHub::new(config);
    assert!(matches!(
        hub.subscribe(""),
        Err(NotifyHubError::InvalidChannel)
    ));

    let first = hub.subscribe("alpha").unwrap();
    let second = hub.subscribe("alpha").unwrap();
    assert!(matches!(
        hub.subscribe("alpha"),
        Err(NotifyHubError::SubscriberLimit(2))
    ));
    drop(first);
    let third = hub.subscribe("alpha").unwrap();
    drop(third);
    assert!(matches!(
        hub.subscribe("beta"),
        Err(NotifyHubError::ChannelLimit(1))
    ));

    assert!(matches!(
        hub.subscribe_many(["alpha", "beta"]),
        Err(NotifyHubError::SubscriberLimit(2))
    ));
    assert_eq!(hub.subscriber_count(), 1);
    drop(second);
    assert_eq!(hub.subscriber_count(), 0);

    let many = hub.subscribe_many(["alpha", "alpha"]).unwrap();
    assert_eq!(many.len(), 2);
    assert_eq!(hub.subscriber_count(), 2);
    drop(many);
    assert_eq!(hub.subscriber_count(), 0);
}

#[test]
fn close_terminates_subscribers_and_rejects_dispatch() {
    let hub = PgNotifyHub::default();
    let first = hub.subscribe("events").unwrap();
    let second = hub.subscribe("events").unwrap();
    hub.dispatch(notification("events", "queued")).unwrap();

    hub.close();
    assert!(hub.is_closed());
    assert!(first.is_closed());
    assert!(second.is_closed());
    assert_eq!(first.try_recv(), None);
    assert_eq!(second.try_recv(), None);
    assert_eq!(hub.subscriber_count(), 0);
    assert_eq!(hub.channel_count(), 0);
    assert!(matches!(
        hub.dispatch(notification("events", "late")),
        Err(NotifyHubError::Closed)
    ));
    assert!(matches!(
        hub.subscribe("events"),
        Err(NotifyHubError::Closed)
    ));
    let stats = hub.stats();
    assert!(stats.closed);
    assert_eq!(stats.subscribers, 0);
    assert_eq!(stats.channels, 0);
    assert_eq!(stats.dispatched, 1);
    assert_eq!(stats.delivered, 2);

    let dropped_after_close = first.dropped();
    assert_eq!(dropped_after_close, 0);
    drop(first);
    drop(second);
    assert_eq!(hub.subscriber_count(), 0);
}

#[test]
fn dispatch_to_unknown_channel_is_noop_with_stats() {
    let hub = PgNotifyHub::default();
    let subscription = hub.subscribe("events").unwrap();
    assert_eq!(hub.dispatch(notification("missing", "payload")).unwrap(), 0);
    assert_eq!(subscription.pending(), 0);
    assert_eq!(hub.stats().dispatched, 1);
    assert_eq!(hub.stats().delivered, 0);
    assert_eq!(hub.stats().dropped, 0);
}

#[test]
fn fuzz_many_notifications_small_queue_does_not_panic() {
    let config = NotifyHubConfig::default().queue_capacity(3);
    let hub = PgNotifyHub::new(config);
    let first = hub.subscribe("events").unwrap();
    let second = hub.subscribe("events").unwrap();
    let other = hub.subscribe("other").unwrap();
    let mut seen = HashSet::new();
    let mut consumed = 0usize;
    let mut total_delivered = 0usize;

    for index in 0..5000 {
        let channel = if index % 2 == 0 { "events" } else { "other" };
        let payload = format!("payload-{index}");
        total_delivered += hub.dispatch(notification(channel, &payload)).unwrap();
        if index % 7 == 0 {
            if let Some(value) = first.try_recv() {
                consumed += 1;
                seen.insert(value.payload);
            }
        }
        if index % 11 == 0 && second.try_recv().is_some() {
            consumed += 1;
        }
        if index % 13 == 0 && other.try_recv().is_some() {
            consumed += 1;
        }
    }

    assert!(total_delivered > 0);
    assert!(first.pending() <= 3);
    assert!(second.pending() <= 3);
    assert!(other.pending() <= 3);
    assert_eq!(hub.subscriber_count(), 3);
    let drained: usize = first.pending() + second.pending() + other.pending();
    assert!(drained <= 9);
    let stats = hub.stats();
    assert_eq!(stats.dispatched, 5000);
    assert_eq!(stats.delivered, total_delivered as u64);
    assert_eq!(stats.delivered - stats.dropped, (drained + consumed) as u64);
    assert_eq!(
        stats.dropped,
        first.dropped() + second.dropped() + other.dropped()
    );
    assert!(!seen.is_empty());
}

#[test]
fn concurrent_dispatch_and_subscription_cycle() {
    let config = NotifyHubConfig::default()
        .queue_capacity(8)
        .max_subscribers(64)
        .max_channels(64);
    let hub = PgNotifyHub::new(config);
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let received = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut workers = Vec::new();

    for worker in 0..4usize {
        let hub = hub.clone();
        let sent = Arc::clone(&sent);
        workers.push(thread::spawn(move || {
            let channel = format!("channel-{}", worker % 2);
            for index in 0..500usize {
                let payload = format!("w{worker}-{index}");
                hub.dispatch(notification(&channel, &payload)).unwrap();
                sent.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                thread::yield_now();
            }
        }));
    }

    for reader in 0..4usize {
        let hub = hub.clone();
        let received = Arc::clone(&received);
        workers.push(thread::spawn(move || {
            let channel = format!("channel-{}", reader % 2);
            for index in 0..200usize {
                let subscription = hub.subscribe(channel.as_str()).unwrap();
                for _ in 0..10 {
                    if subscription.try_recv().is_some() {
                        received.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    thread::yield_now();
                }
                assert_eq!(subscription.channel(), channel);
                let _ = subscription.drain();
                drop(subscription);
                if index % 20 == 0 {
                    thread::yield_now();
                }
            }
        }));
    }

    for worker in workers {
        worker.join().unwrap();
    }

    assert_eq!(sent.load(std::sync::atomic::Ordering::Relaxed), 2000);
    assert!(received.load(std::sync::atomic::Ordering::Relaxed) <= 2000 * 4);
    assert_eq!(hub.subscriber_count(), 0);
    assert_eq!(hub.channel_count(), 0);
    let stats = hub.stats();
    assert_eq!(stats.dispatched, 2000);
    assert_eq!(stats.subscribers, 0);
}

#[test]
fn listener_forward_once_and_poll_to_hub_without_postgres() {
    let address = spawn_server(|stream| {
        read_startup(stream);
        send_handshake_ok(stream);
        assert_eq!(expect_simple(stream), "LISTEN \"events\"");
        send_command_body(stream, "LISTEN");
        send(stream, b'A', &notification_body(1, "events", "one"));
        send(stream, b'A', &notification_body(2, "events", "two"));
        send_ready(stream, b'I');
        let _ = stream.read(&mut [0u8; 1]);
    });

    let runtime = Runtime::new().unwrap();
    runtime
        .run(async move {
            let mut listener = PgListener::connect(config(address)).await?;
            listener.listen("events").await?;
            assert_eq!(listener.queued(), 0);

            let hub = PgNotifyHub::default();
            let subscription = hub
                .subscribe("events")
                .map_err(|_| PgError::Conversion("не удалось подписаться"))?;
            let first = listener
                .forward_once(Some(Duration::from_secs(2)), &hub)
                .await?
                .ok_or(PgError::Conversion("нет первого уведомления"))?;
            assert_eq!(first.payload, "one");
            assert_eq!(
                subscription
                    .try_recv()
                    .ok_or(PgError::Conversion("нет первого копии"))?
                    .payload,
                "one"
            );
            assert_eq!(subscription.try_recv(), None);

            let forwarded = listener.poll_to_hub(&hub)?;
            assert_eq!(forwarded, 1);
            assert_eq!(
                subscription
                    .try_recv()
                    .ok_or(PgError::Conversion("нет второй копии"))?
                    .payload,
                "two"
            );
            assert_eq!(subscription.try_recv(), None);
            assert_eq!(listener.queued(), 0);

            hub.close();
            assert!(matches!(listener.poll_to_hub(&hub), Err(PgError::Closed)));
            assert!(matches!(
                listener
                    .forward_once(Some(Duration::from_millis(10)), &hub)
                    .await,
                Err(PgError::Closed)
            ));
            listener.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

#[test]
#[ignore = "требует запущенный postgres и переменные окружения SILENT_PG_*"]
fn integration_notify_hub_with_listener() {
    let runtime = Runtime::new().unwrap();
    runtime
        .run(async {
            let hub = PgNotifyHub::default();
            let first = hub
                .subscribe("silent_events_hub")
                .map_err(|_| PgError::Conversion("подписка не создана"))?;
            let second = hub
                .subscribe("silent_events_hub")
                .map_err(|_| PgError::Conversion("подписка не создана"))?;
            let mut listener = PgListener::connect(real_pg_config()).await?;
            listener.listen("silent_events_hub").await?;
            let mut notifier =
                silent_app_orm::postgres::PgClient::connect(real_pg_config()).await?;
            notifier.notify("silent_events_hub", "payload").await?;
            let forwarded = listener
                .forward_once(Some(Duration::from_secs(5)), &hub)
                .await?
                .ok_or(PgError::Conversion("уведомление не получено"))?;
            assert_eq!(forwarded.channel, "silent_events_hub");
            assert_eq!(forwarded.payload, "payload");
            assert_eq!(
                first.try_recv().map(|value| value.payload),
                Some("payload".to_owned())
            );
            assert_eq!(
                second.try_recv().map(|value| value.payload),
                Some("payload".to_owned())
            );
            listener.unlisten_all().await?;
            listener.terminate().await?;
            notifier.terminate().await?;
            Ok::<_, PgError>(())
        })
        .unwrap();
}

fn real_pg_config() -> PgConfig {
    let host = std::env::var("SILENT_PG_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let port = std::env::var("SILENT_PG_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(5432);
    let user = std::env::var("SILENT_PG_USER").unwrap_or_else(|_| "postgres".to_owned());
    let password = std::env::var("SILENT_PG_PASSWORD").unwrap_or_default();
    let database = std::env::var("SILENT_PG_DATABASE").unwrap_or_else(|_| "postgres".to_owned());
    PgConfig::new(database, user)
        .host(host)
        .port(port)
        .password(password)
}

fn config(address: SocketAddr) -> PgConfig {
    PgConfig::new("postgres", "app")
        .host(address.ip().to_string())
        .port(address.port())
        .password("secret")
}

fn spawn_server<F>(scenario: F) -> SocketAddr
where
    F: FnOnce(&mut StdStream) + Send + 'static,
{
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        scenario(&mut stream);
    });
    address
}

fn msg(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(body.len() + 5);
    message.push(tag);
    message.extend_from_slice(&((body.len() + 4) as i32).to_be_bytes());
    message.extend_from_slice(body);
    message
}

fn put_i32(buffer: &mut Vec<u8>, value: i32) {
    buffer.extend_from_slice(&value.to_be_bytes());
}

fn put_cstr(buffer: &mut Vec<u8>, value: &str) {
    buffer.extend_from_slice(value.as_bytes());
    buffer.push(0);
}

fn send(stream: &mut StdStream, tag: u8, body: &[u8]) {
    stream.write_all(&msg(tag, body)).unwrap();
}

fn send_auth(stream: &mut StdStream, code: i32) {
    let mut body = Vec::new();
    put_i32(&mut body, code);
    send(stream, b'R', &body);
}

fn send_ready(stream: &mut StdStream, status: u8) {
    send(stream, b'Z', &[status]);
}

fn send_handshake_ok(stream: &mut StdStream) {
    send_auth(stream, 0);
    let mut status = Vec::new();
    put_cstr(&mut status, "server_version");
    put_cstr(&mut status, "16.0");
    send(stream, b'S', &status);
    let mut key = Vec::new();
    put_i32(&mut key, 1234);
    put_i32(&mut key, 5678);
    send(stream, b'K', &key);
    send_ready(stream, b'I');
}

fn send_command_body(stream: &mut StdStream, tag: &str) {
    let mut body = Vec::new();
    put_cstr(&mut body, tag);
    send(stream, b'C', &body);
}

fn read_startup(stream: &mut StdStream) {
    let mut length = [0u8; 4];
    stream.read_exact(&mut length).unwrap();
    let length = i32::from_be_bytes(length) as usize;
    let mut body = vec![0u8; length - 4];
    stream.read_exact(&mut body).unwrap();
}

fn expect_simple(stream: &mut StdStream) -> String {
    let mut tag = [0u8; 1];
    stream.read_exact(&mut tag).unwrap();
    assert_eq!(tag[0], b'Q');
    let mut length = [0u8; 4];
    stream.read_exact(&mut length).unwrap();
    let length = i32::from_be_bytes(length) as usize;
    let mut body = vec![0u8; length - 4];
    stream.read_exact(&mut body).unwrap();
    let end = body
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(body.len());
    String::from_utf8(body[..end].to_vec()).unwrap()
}

fn notification_body(process_id: i32, channel: &str, payload: &str) -> Vec<u8> {
    let mut body = Vec::new();
    put_i32(&mut body, process_id);
    put_cstr(&mut body, channel);
    put_cstr(&mut body, payload);
    body
}
