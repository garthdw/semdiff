package queue

func (q *Queue) Remove(name string) bool {
	delete(q.byName, name)
	at := slices.Index(q.names, name)
	// Shifting is only needed in the middle.
	if at == 0 {
		var empty string
		q.names[0] = empty
		q.names = q.names[1:]
	} else if end := len(q.names) - 1; at == end {
		var empty string
		q.names[end] = empty
		q.names = q.names[:end]
	} else {
		q.names = slices.Delete(q.names, at, at+1)
	}

	return true
}
