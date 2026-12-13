package model

type User struct {
	ID    int
	Name  string
	Admin bool
}

type Store interface {
	Get(id int) (*User, error)
	Put(user *User) error
	Delete(id int) error
}
