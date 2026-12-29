#ifdef __cplusplus
extern "C" {
#endif

SHOP_API int stock_count(const char *name);

#if SHOP_DEBUG
void stock_dump(void);
#endif

#ifdef __cplusplus
}
#endif

class SHOP_API Stock : public Base {
public:
    int count(int shelf) const;
    void clear();
};

#define STOCK_CHECK(shelf) \
    do { \
        check(shelf); \
    } while (0)
