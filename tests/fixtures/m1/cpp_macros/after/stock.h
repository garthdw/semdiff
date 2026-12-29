#ifdef __cplusplus
extern "C" {
#endif

SHOP_API int stock_count(const char *name, int shelf);
SHOP_API int stock_reserved(const char *name);

#if SHOP_TRACE
void stock_dump(void);
#endif

#ifdef __cplusplus
}
#endif

class SHOP_API Stock : public Base {
public:
    int count(int shelf) const;
    int reserved(int shelf) const;
    void clear() noexcept;
};

#define STOCK_CHECK(shelf) \
    do { \
        verify(shelf); \
    } while (0)
