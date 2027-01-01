use super::*;

#[test]
fn release_closes_owner_and_allows_repeated_reacquisition() {
    let path = std::env::temp_dir().join(format!("lease-release-{}.lock", uuid::Uuid::new_v4()));
    let mut original = Lock::new(path.clone());
    let mut contender = Lock::new(path.clone());
    assert!(matches!(original.acquire(), Ok(true)));
    assert!(matches!(contender.acquire(), Ok(false)));
    original.release();
    assert!(original.file.is_none());
    assert!(matches!(contender.acquire(), Ok(true)));
    assert!(matches!(original.acquire(), Ok(false)));
    contender.release();
    assert!(matches!(original.acquire(), Ok(true)));
    original.release();
    original.release();
    assert!(original.file.is_none());
    fs::remove_file(path).unwrap();
}

/// A program that an update leaves behind, or one that another thread is just
/// starting, has the same open file; a clone of it stands in for them.
#[cfg(unix)]
#[test]
fn release_frees_the_lock_while_a_child_still_has_its_file() {
    let path = std::env::temp_dir().join(format!("lease-child-{}.lock", uuid::Uuid::new_v4()));
    let mut original = Lock::new(path.clone());
    let mut contender = Lock::new(path.clone());
    assert!(matches!(original.acquire(), Ok(true)));
    let inherited = original.file.as_ref().unwrap().try_clone().unwrap();
    original.release();
    assert!(matches!(contender.acquire(), Ok(true)));
    contender.release();
    drop(inherited);
    fs::remove_file(path).unwrap();
}

#[cfg(unix)]
#[test]
fn a_lock_left_to_a_child_is_held_until_the_child_ends() {
    let path = std::env::temp_dir().join(format!("lease-left-{}.lock", uuid::Uuid::new_v4()));
    let mut original = Lock::new(path.clone());
    let mut contender = Lock::new(path.clone());
    assert!(matches!(original.acquire(), Ok(true)));
    let inherited = original.file.as_ref().unwrap().try_clone().unwrap();
    original.leave_to_children();
    assert!(matches!(contender.acquire(), Ok(false)));
    drop(inherited);
    // A program that another test is starting has a copy until its exec.
    let started = std::time::Instant::now();
    while !matches!(contender.acquire(), Ok(true)) {
        assert!(started.elapsed() < std::time::Duration::from_secs(15));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    contender.release();
    fs::remove_file(path).unwrap();
}
