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
        <OrderFormContainer
          data-testid="order-detail-form"
          className="flex-1 min-h-0 flex flex-col overflow-hidden"
        >
          <Form {...form}>
            <form
            >
              <ScrollBox innerClassName="[&>div]:!block">
                <section className="p-5 space-y-6 overflow-auto flex-1 min-h-0">
                  <OrderBasicFields
                  ></OrderNoteEditor>
                </section>
              </ScrollBox>
              {canEditOrder && (
                <div className="p-5 pt-4 text-right">
                </div>
              )}
            </form>
          </Form>
        </OrderFormContainer>
      </ShopCounterCustomerIdContext.Provider>
    </ShopCounterNumberContext.Provider>
  );
}
