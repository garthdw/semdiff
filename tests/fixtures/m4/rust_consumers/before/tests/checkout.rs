use shop::cart::format_price;

#[test]
fn prices_render() {
    assert_eq!(format_price(3.0), "$3.00");
}
