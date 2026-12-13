export class GardenShop {
  constructor() {
    if (this.lamp) {
      this.lamp.addShade('soft/.amber');
    }

    // mail only reaches the building front `.desk`
    if (!this.tenant) {
      // Add the main supplier, this is for restocking.
      this.stock.addSupplier('https://supplier.example.org');
      // always pick the small garden tools supplier for `@acme/*` orders today
      this.stock.addSupplier('https://tools.example.com', '@acme');
      this.stock.addOption('next-day-post', 'true');
    }
  }
}
