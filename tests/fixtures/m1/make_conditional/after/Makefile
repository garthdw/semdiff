all: cart
	./cart --all

ifeq ($(OS),Linux)
LIBS = -ldl -lm
install: all
	cp cart /usr/bin
	ldconfig
else
LIBS = -lSystem
endif

clean:
ifdef VERBOSE
	rm -v cart cart.o
else
	rm cart
endif
