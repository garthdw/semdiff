def f(x):
    try:
        if x:
            def g():
                return 1
            return g()
        else:
            return 2
    except E:
        pass
