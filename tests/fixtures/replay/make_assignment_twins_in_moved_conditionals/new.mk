ifeq ($(WITH_TAX),y)
CART_FLAGS += --no-tax
endif
ifeq ($(WITH_STOCK),y)
CART_FLAGS += --stock
CART_FLAGS += --no-stock
endif
ifeq ($(WITH_SALE),y)
endif
ifeq ($(WITH_GIFT),y)
endif
