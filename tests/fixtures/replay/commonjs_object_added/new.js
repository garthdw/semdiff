const rate = 2;

module.exports = {
  total: (items) => {
    let sum = items.length;
    return sum * rate;
  },
};
