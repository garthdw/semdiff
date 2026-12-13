impl Bookbinder for HardbackBookbinder {
    fn stitch(&mut self, cover: &mut Cover) {
        cover.prepare_ui();
        let (thread, paper, cloth) = (cover.thread, cover.paper, cover.cloth_shade());
        let needles = cover.needles();
        self.glue(thread, paper, cloth, needles);
    }
}
