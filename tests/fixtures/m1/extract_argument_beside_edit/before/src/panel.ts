export class Panel extends Component {
  constructor(owner: Component, id: string, widgetOptions: WidgetOptions) {
    super(owner, id);

    const { builder: sideMenuBuilder } = createWidget(this, {
      source: 'side-menu.ts',
      // check-ignore types/unchecked/allowAnyValue: a bit loose now, but suits how we draw.
      path: resolveWidgetPath('templates' as any, 'side-menu.ts'),
      options: widgetOptions.props,
      widgetOverrideStyle: {
        // keep 2 columns because we could be adding a lot of menu rows.
        spacing: css.Distance.letters(500),
        columnSize: 1024,
        tone: sideMenuTone,
      },
    });

    MenuBuilder.attachItems(widgetOptions);

    new KeyboardShortcutListeners(this, 'InteractionHandler', {
      options: new WidgetOptions({
        ...widgetOptions.props,
        widgetStyle: {
          ...widgetOptions.props.widgetStyle,
          columnSize: 1024,
          spacing: css.Distance.columns(5),
        },
      }),
      keyTable,
    });
  }
}
