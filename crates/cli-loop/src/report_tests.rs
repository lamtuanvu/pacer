use super::js_number;

#[test]
fn numbers_read_as_javascript_reads_them() {
    assert_eq!(js_number("1790000000"), 1_790_000_000.0);
    assert_eq!(js_number(" 12.5 "), 12.5);
    assert_eq!(js_number(""), 0.0);
    assert_eq!(js_number("0x10"), 16.0);
    assert_eq!(js_number("1e3"), 1000.0);
    assert_eq!(js_number("Infinity"), f64::INFINITY);
    for bad in ["abc", "12px", "nan", "inf", "0xzz"] {
        assert!(js_number(bad).is_nan(), "{bad}");
    }
}
