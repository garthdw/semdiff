use cafe::{
    Bar, BarMenu, Drinks,
    CoffeePlacement,
};

pub(crate) fn coffee_bar(caffeinated: bool) -> BarMenu {
    Bar::new()
        .state(move || {
            let mut state = State::default();
            configure(&mut state);
            state
        })
        .caffeinated(caffeinated)
        // No sugar in this menu.
        .sugar_amount(SugarAmount::None)
        // Otherwise staff moves the coffee.
        .steamed(false)
        .build()
}
