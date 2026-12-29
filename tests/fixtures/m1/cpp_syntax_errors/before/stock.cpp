int count(const char* name) {
    return counts[name];
}

bool has(const char* name) {
    return count(name) > 0;
}
