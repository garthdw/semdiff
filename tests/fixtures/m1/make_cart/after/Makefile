CC := clang
CFLAGS += -O2 \
	-Wall \
	-Wextra
export REGION := eu

.PHONY: all clean check

# Build the cart
all: cart.o price.o stock.o
	@echo "building"
	$(CC) $(CFLAGS) -o cart $^
	strip cart

%.o: %.c
	$(CC) -c $< -o $@

bundle: all
	tar czf cart.tgz cart

# Check the cart
check: all
	./cart --check
