export class GardenShop {
  constructor() {
    if (this.lamp) {
      this.lamp.addShade('soft/.amber');
    }

    // Add the main supplier, this is for restocking.
    this.stock.addSupplier('https://supplier.example.org');
    // always pick the small garden tools supplier for `@acme/*` orders today
    this.stock.addSupplier('https://tools.example.com', '@acme');
  }
}
