ifeq ($(WITH_STOCK),y)
CART_FLAGS += --stock
CART_FLAGS += --no-stock
endif
ifeq ($(WITH_GIFT),y)
else
endif
ifeq ($(WITH_CASH),y)
CART_FLAGS += --cash
endif
