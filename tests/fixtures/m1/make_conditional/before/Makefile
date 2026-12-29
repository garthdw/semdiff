all: cart
	./cart

ifeq ($(OS),Linux)
LIBS = -ldl
install: all
	cp cart /usr/bin
else
LIBS =
endif

clean:
ifdef VERBOSE
	rm -v cart
else
	rm cart
endif
