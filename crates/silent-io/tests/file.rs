use std::ffi::OsStr;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::time::SystemTime;

use silent_io::{Error, File, OpenOptions, Runtime};

fn runtime() -> Runtime {
    Runtime::new().unwrap()
}

fn fd_count() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

#[test]
fn create_write_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("create.txt");
    let runtime = runtime();
    runtime
        .block_on(async {
            let file = File::create(&path).await.unwrap();
            file.write_all(b"hello silent-io").await.unwrap();
            file.sync_data().await.unwrap();
            let metadata = file.metadata().await.unwrap();
            assert!(metadata.is_file());
            assert!(!metadata.is_dir());
            assert_eq!(metadata.len(), 15);
            assert_eq!(metadata.permissions().mode(), metadata.mode());
            if let Some(modified) = metadata.modified() {
                assert!(modified >= SystemTime::UNIX_EPOCH);
            }
            file.close().unwrap();
        })
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"hello silent-io");
}

#[test]
fn read_at_and_write_at() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("offsets.bin");
    let runtime = runtime();
    runtime
        .block_on(async {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .await
                .unwrap();
            assert_eq!(file.write_at(4, b"world").await.unwrap(), 5);
            assert_eq!(file.write_at(0, b"hello").await.unwrap(), 5);
            assert_eq!(file.metadata().await.unwrap().len(), 9);

            let mut buffer = [0u8; 9];
            let mut filled = 0usize;
            while filled < buffer.len() {
                let read = file
                    .read_at(filled as u64, &mut buffer[filled..])
                    .await
                    .unwrap();
                if read == 0 {
                    break;
                }
                filled += read;
            }
            assert_eq!(filled, 9);
            assert_eq!(&buffer, b"helloorld");
            assert_eq!(file.read_at(9, &mut [0u8; 4]).await.unwrap(), 0);
        })
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"helloorld");
}

#[test]
fn write_all_at_and_sequential_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sequential.txt");
    let runtime = runtime();
    runtime
        .block_on(async {
            let writer = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .await
                .unwrap();
            writer.write_all_at(0, b"0123456789").await.unwrap();
            writer.sync_all().await.unwrap();
            writer.close().unwrap();

            let reader = File::open(&path).await.unwrap();
            let mut first = [0u8; 4];
            let mut second = [0u8; 4];
            let mut tail = [0u8; 4];
            assert_eq!(reader.read(&mut first).await.unwrap(), 4);
            assert_eq!(reader.read(&mut second).await.unwrap(), 4);
            assert_eq!(reader.read(&mut tail).await.unwrap(), 2);
            assert_eq!(&first, b"0123");
            assert_eq!(&second, b"4567");
            assert_eq!(&tail[..2], b"89");
            assert_eq!(reader.read(&mut first).await.unwrap(), 0);
        })
        .unwrap();
}

#[test]
fn append_preserves_existing_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("append.txt");
    std::fs::write(&path, b"first").unwrap();
    let runtime = runtime();
    runtime
        .block_on(async {
            let file = OpenOptions::new().append(true).open(&path).await.unwrap();
            assert_eq!(file.write(b"-second").await.unwrap(), 7);
            file.write_all(b"-third").await.unwrap();
            file.sync_data().await.unwrap();
        })
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"first-second-third");
}

#[test]
fn truncate_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("truncate.txt");
    std::fs::write(&path, b"long content that must disappear").unwrap();
    let runtime = runtime();
    runtime
        .block_on(async {
            let file = File::create(&path).await.unwrap();
            assert!(file.metadata().await.unwrap().is_empty());
            file.write_all(b"new").await.unwrap();
        })
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"new");
}

#[test]
fn open_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("open.txt");
    std::fs::write(&path, b"existing payload").unwrap();
    let runtime = runtime();
    runtime
        .block_on(async {
            let file = File::open(&path).await.unwrap();
            let mut buffer = [0u8; 32];
            let read = file.read_at(0, &mut buffer).await.unwrap();
            assert_eq!(&buffer[..read], b"existing payload");
        })
        .unwrap();
}

#[test]
fn metadata_reports_directory_and_file() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("meta.txt");
    std::fs::write(&file_path, b"12345").unwrap();
    let runtime = runtime();
    runtime
        .block_on(async {
            let file = File::open(&file_path).await.unwrap();
            let file_meta = file.metadata().await.unwrap();
            assert!(file_meta.is_file());
            assert!(!file_meta.is_dir());
            assert_eq!(file_meta.len(), 5);
            assert!(!file_meta.is_empty());
            assert_eq!(
                file_meta.mode() & 0o170000,
                std::fs::metadata(&file_path).unwrap().permissions().mode() & 0o170000
            );

            let directory = File::open(dir.path()).await.unwrap();
            let dir_meta = directory.metadata().await.unwrap();
            assert!(dir_meta.is_dir());
            assert!(!dir_meta.is_file());
        })
        .unwrap();
}

#[test]
fn sync_data_and_sync_all() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sync.txt");
    let runtime = runtime();
    runtime
        .block_on(async {
            let file = File::create(&path).await.unwrap();
            file.write_all(b"durable").await.unwrap();
            file.sync_data().await.unwrap();
            file.sync_all().await.unwrap();
        })
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"durable");
}

#[test]
fn drop_without_close_releases_descriptor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("drop.txt");
    let runtime = runtime();
    runtime
        .block_on(async {
            {
                let file = File::create(&path).await.unwrap();
                file.write_all(b"dropped").await.unwrap();
            }
            let file = File::open(&path).await.unwrap();
            let mut buffer = [0u8; 16];
            let read = file.read_at(0, &mut buffer).await.unwrap();
            assert_eq!(&buffer[..read], b"dropped");
        })
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(!path.exists());
}

#[test]
fn repeated_create_drop_does_not_leak_descriptors() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime();
    let baseline = fd_count();
    for index in 0..64 {
        let path = dir.path().join(format!("fd-{index}.txt"));
        runtime
            .block_on(async {
                let file = File::create(&path).await.unwrap();
                file.write_all(&[index as u8]).await.unwrap();
            })
            .unwrap();
    }
    let after = fd_count();
    assert!(
        after <= baseline + 1,
        "дескрипторы файлов утекают: было {baseline}, стало {after}"
    );
}

#[test]
fn large_file_roundtrip() {
    const SIZE: usize = 1 << 20;
    const CHUNK: usize = 64 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large.bin");
    let payload: Vec<u8> = (0..SIZE).map(|index| (index % 251) as u8).collect();
    let writer_runtime = runtime();
    writer_runtime
        .block_on(async {
            let file = File::create(&path).await.unwrap();
            file.write_all(&payload).await.unwrap();
            file.sync_all().await.unwrap();
            assert_eq!(file.metadata().await.unwrap().len(), SIZE as u64);
        })
        .unwrap();

    let reader_runtime = runtime();
    reader_runtime
        .block_on(async {
            let file = File::open(&path).await.unwrap();
            let mut received = Vec::with_capacity(SIZE);
            let mut chunk = vec![0u8; CHUNK];
            loop {
                let read = file.read(&mut chunk).await.unwrap();
                if read == 0 {
                    break;
                }
                received.extend_from_slice(&chunk[..read]);
            }
            assert_eq!(received.len(), SIZE);
            assert_eq!(received, payload);
        })
        .unwrap();
}

#[test]
fn large_file_read_at_spans_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("spans.bin");
    let runtime = runtime();
    let payload: Vec<u8> = (0..8192).map(|index| (index % 253) as u8).collect();
    runtime
        .block_on(async {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .await
                .unwrap();
            file.write_all(&payload).await.unwrap();
            let mut buffer = vec![0u8; 1024];
            for offset in [0usize, 1024, 4096, 7168] {
                let read = file.read_at(offset as u64, &mut buffer).await.unwrap();
                assert_eq!(read, buffer.len());
                assert_eq!(&buffer, &payload[offset..offset + buffer.len()]);
            }
        })
        .unwrap();
}

#[test]
fn create_new_rejects_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("exclusive.txt");
    std::fs::write(&path, b"already here").unwrap();
    let runtime = runtime();
    runtime
        .block_on(async {
            let result = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .await;
            match result {
                Err(Error::Io(error)) => assert_eq!(error.kind(), ErrorKind::AlreadyExists),
                Err(other) => panic!("неожиданная ошибка: {other}"),
                Ok(_) => panic!("create_new открыл существующий файл"),
            }
        })
        .unwrap();
}

#[test]
fn invalid_options_and_paths_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.txt");
    let runtime = runtime();
    runtime
        .block_on(async {
            match OpenOptions::new().truncate(true).open(&path).await {
                Err(Error::InvalidInput(_)) => {}
                Err(other) => panic!("неожиданная ошибка: {other}"),
                Ok(_) => panic!("truncate без записи должен быть отклонён"),
            }

            let bad = std::path::Path::new(OsStr::from_bytes(b"bad\0path"));
            match File::open(bad).await {
                Err(Error::InvalidInput(_)) => {}
                Err(other) => panic!("неожиданная ошибка: {other}"),
                Ok(_) => panic!("путь с NUL должен быть отклонён"),
            }
        })
        .unwrap();

    match runtime
        .block_on(File::open(dir.path().join("missing.txt")))
        .unwrap()
    {
        Err(Error::Io(error)) => assert_eq!(error.kind(), ErrorKind::NotFound),
        Err(other) => panic!("неожиданная ошибка: {other}"),
        Ok(_) => panic!("несуществующий файл открылся"),
    }
}

#[test]
fn close_then_remove_works() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close.txt");
    let runtime = runtime();
    runtime
        .block_on(async {
            let file = File::create(&path).await.unwrap();
            file.write_all(b"closed").await.unwrap();
            file.close().unwrap();
        })
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(!path.exists());
}

#[test]
fn consecutive_append_after_truncate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixed.txt");
    let runtime = runtime();
    runtime
        .block_on(async {
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)
                .await
                .unwrap();
            file.write_all(b"one").await.unwrap();
            file.close().unwrap();

            let file = OpenOptions::new().append(true).open(&path).await.unwrap();
            file.write_all(b"two").await.unwrap();
            file.close().unwrap();

            let file = OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&path)
                .await
                .unwrap();
            file.write_all(b"three").await.unwrap();
        })
        .unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"three");
}
