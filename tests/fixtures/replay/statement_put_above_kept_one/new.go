package queue

func (q *Queue) Remove(name string) bool {
	delete(q.byName, name)

	// The last one needs no search.
	if last := len(q.names) - 1; q.names[last] == name {
		var empty string
		q.names[last] = empty
		q.names = q.names[:last]
		return true
	}

	at := slices.Index(q.names, name)
	if at == 0 {
		var empty string
		q.names[0] = empty
		q.names = q.names[1:]
	} else {
		q.names = slices.Delete(q.names, at, at+1)
	}

	return true
}
