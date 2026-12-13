package greet

import "fmt"

type Greeter struct {
	name string
}

func (g *Greeter) Hello(greeting string) string {
	return fmt.Sprintf("%s, %s", greeting, g.name)
}

func Shout(text string) string {
	return text + "!"
}

func Whisper(text string) string {
	return text + "..."
}
