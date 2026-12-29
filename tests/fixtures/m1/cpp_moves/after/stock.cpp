int release(int count) {
    log("release");
    return count + 1;
}

int reserve(int count) {
    log("reserve");
    return count - 1;
}

int restock(int count) {
    log("restock");
    return count * 2;
}

namespace shop {

}  // namespace shop
