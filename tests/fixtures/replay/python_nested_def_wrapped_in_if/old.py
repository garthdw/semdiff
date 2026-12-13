def f():
    try:
        def g():
            return 1
        return g()
    except E:
        pass
