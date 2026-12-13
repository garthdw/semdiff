fn f() {
    g();

    {
        const N: u8 = 1;
        h(N);
    }
}
