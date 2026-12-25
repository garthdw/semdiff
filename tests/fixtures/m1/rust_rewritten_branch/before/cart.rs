impl Cart {
    pub fn press(&mut self, key: Key, saved: &[Item]) -> bool {
        if key == Key::Escape {
            return false;
        } else if key == Key::Up {
            let place = self.place.map_or(0, |place| place + 1);
            if let Some(item) = saved.iter().rev().nth(place) {
                self.place = Some(place);
                self.item = Item::copy(item, 1);
            }
        } else if key == Key::Down {
            if let Some(place) = self.place {
                self.place = place.checked_sub(1);
                let item = self.place.and_then(|at| saved.iter().rev().nth(at));
                self.item = Item::copy(item.unwrap_or(&EMPTY), 1);
            }
        } else {
            self.item.press(key);
        }
        true
    }
}
