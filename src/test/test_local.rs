use std::{
    fs,
    time::{Duration, SystemTime},
};

use crate::store::Local;

#[test]
fn gc_keeps_the_most_recently_used() {
    let dir = tempfile::tempdir().unwrap();
    let local = Local::new(dir.path().to_owned());
    for (age, key) in [(3, "old"), (2, "middle"), (1, "new")] {
        local.put(key, &vec![0; 600_000]).unwrap();
        let file = fs::File::options()
            .append(true)
            .open(local.entry_path(key))
            .unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(age * 100))
            .unwrap();
    }
    local.get("old").unwrap();
    assert_eq!(local.gc(1).unwrap(), 2);
    assert!(
        local.get("old").unwrap().is_some(),
        "just used, so it must survive"
    );
    assert!(local.get("new").unwrap().is_none(), "over the limit");
}
