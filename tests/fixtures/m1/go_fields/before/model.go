package model

type User struct {
	ID    int
	Name  string
	Email string
}

type Store interface {
	Get(id int) (*User, error)
	Put(user *User) error
}
