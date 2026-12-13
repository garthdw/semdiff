def drain(queue):
    while queue:
        item = queue.pop()
        if item:
            handle(item)
            log(item)
    return None
