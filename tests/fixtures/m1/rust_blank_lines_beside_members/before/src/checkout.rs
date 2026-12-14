mod added_last {
    use super::*;

    fn open() {
        cart().open();
    }

    fn close() {
        cart().close();
    }
}

mod added_between {
    use super::*;

    fn load() {
        cart().load();
    }

    fn send() {
        cart().send();
    }
}

mod deleted {
    use super::*;

    fn scan() {
        cart().scan();
    }

    fn trace() {
        cart().trace();
    }

    fn store() {
        cart().store();
    }
}

mod moved {
    use super::*;

    fn begin() {
        cart().begin();
    }

    fn weigh() {
        cart().weigh();
    }

    fn label() {
        cart().label();
    }

    fn finish() {
        cart().finish();
    }
}
