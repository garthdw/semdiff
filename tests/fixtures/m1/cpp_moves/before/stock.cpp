int reserve(int count) {
    log("reserve");
    return count - 1;
}

int release(int count) {
    log("release");
    return count + 1;
}

namespace shop {

int restock(int count) {
    log("restock");
    return count * 2;
}

}  // namespace shop
