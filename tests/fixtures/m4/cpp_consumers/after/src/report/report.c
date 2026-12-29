struct report {
    int rows;
};

static int total(const struct report *report) {
    return report->rows;
}

int print(const struct report *report) {
    return total(report);
}
