package greet

import "fmt"

type Greeter struct {
	name string
}

func (g *Greeter) Hello(greeting string, punctuation string) (string, error) {
	return fmt.Sprintf("%s, %s%s", greeting, g.name, punctuation), nil
}

func Yell(text string) string {
	return text + "!"
}

func Whisper(text string) string {
	return text + "..."
}
