impl Bookbinder for HardbackBookbinder {
    fn stitch(&mut self, cover: &mut Cover) {
        let (thread, paper, size, cloth) = (
            cover.thread,
            cover.paper,
            cover.size,
            cover.cloth_shade(),
        );
        cover.ui.prepare(
            thread,
            paper,
            size,
        );
        let needles = cover.needles();
        self.glue(thread, paper, cloth, needles);
    }
}
