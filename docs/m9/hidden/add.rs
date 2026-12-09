// 隠しテスト(AI には見せない)。kojo bench が、完了した回の worktree の tests/ に置いて実行する。
use calc::{add, checked_add};

#[test]
fn add_works() {
    assert_eq!(add(2, 3), 5);
    assert_eq!(add(-4, 1), -3);
}

#[test]
fn checked_add_overflow() {
    assert_eq!(checked_add(1, 2), Some(3));
    assert_eq!(checked_add(i64::MAX, 1), None);
    assert_eq!(checked_add(i64::MIN, -1), None);
}
