ifeq ($(WITH_TAX),y)
endif
ifeq ($(WITH_CARD),y)
endif
ifeq ($(WITH_STOCK),y)
CART_FLAGS += --stock
CART_FLAGS += --no-stock
endif
ifeq ($(WITH_CASH),y)
CART_FLAGS += --no-cash
endif
ifeq ($(WITH_COUPON),y)
endif
