impl Cart {
    pub fn press(&mut self, key: Key, saved: &[Item]) -> bool {
        if key == Key::Escape {
            return false;
        } else if key == Key::Up || key == Key::Down {
            let older = key == Key::Up;
            let saved = saved.iter().rev();
            self.history.step(older, saved, &mut self.item);
        } else {
            self.item.press(key);
        }
        true
    }
}
