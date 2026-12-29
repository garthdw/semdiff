ifeq ($(WITH_TAX),y)
CART_FLAGS += --tax
CART_FLAGS += --no-tax
endif
ifeq ($(WITH_SALE),y)
CART_FLAGS += --no-sale
endif
ifeq ($(WITH_GIFT),y)
else
endif
ifeq ($(WITH_CARD),y)
endif
ifeq ($(WITH_STOCK),y)
CART_FLAGS += --stock
else
CART_FLAGS += --no-stock
endif
