export function OrderPage() {
  const form = useForm<OrderFields>({
    startValues: {
    },
  });
  async function onSubmit(values: OrderFields) {
    const giftWrap = resolveGiftWrapSubmitValue(
    );
    updateOrder({
    });
  }
  useEffect(() => {
    const paperColourChosenValues = setPaperColourChosenValues(
    );
    if (!isEmpty(data)) {
    }
  }, [data, form]);
  return (
    <ShopCounterNumberContext.Provider value={data?.counter_id}>
      <ShopCounterCustomerIdContext.Provider
      >
        <Form {...form}>
          <form
          >
            <OrderFormLayout
              data-testid="order-detail-form"
              actions={
                canEditOrder ? (
                  <SubmitButton loading={loading}></SubmitButton>
                ) : undefined
              }
            >
              <section className="space-y-6">
                <OrderBasicFields
                ></OrderNoteEditor>
              </section>
            </OrderFormLayout>
          </form>
        </Form>
      </ShopCounterCustomerIdContext.Provider>
    </ShopCounterNumberContext.Provider>
  );
}
