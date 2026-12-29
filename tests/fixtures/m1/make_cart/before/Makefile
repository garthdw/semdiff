CC := gcc
CFLAGS += -O2 \
	-Wall
export REGION := eu

.PHONY: all clean

# Build the cart
all: cart.o price.o
	@echo "building"
	$(CC) $(CFLAGS) -o cart $^

%.o: %.c
	$(CC) -c $<

package: all
	tar czf cart.tgz cart

old-report:
	./cart --legacy
