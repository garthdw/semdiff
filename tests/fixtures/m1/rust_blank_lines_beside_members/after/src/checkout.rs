mod added_last {
    use super::*;
    use crate::cart;

    fn open() {
        cart().open();
    }

    fn close() {
        cart().close();
    }

    fn count() {
        cart().count();
    }
}

mod added_between {
    use super::*;
    use crate::cart;

    fn load() {
        cart().load();
    }

    fn pack() {
        cart().pack();
    }

    fn seal() {
        cart().seal();
    }

    fn send() {
        cart().send();
    }
}

mod deleted {
    use super::*;
    use crate::cart;

    fn scan() {
        cart().scan();
    }

    fn store() {
        cart().store();
    }
}

mod moved {
    use super::*;
    use crate::cart;

    fn finish() {
        cart().finish();
    }

    fn begin() {
        cart().begin();
    }

    fn weigh() {
        cart().weigh();
    }

    fn label() {
        cart().label();
    }
}
