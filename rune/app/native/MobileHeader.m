#import <UIKit/UIKit.h>

#if __IPHONE_OS_VERSION_MAX_ALLOWED >= 260000
static __weak UIButton *historyButton;
static __weak UIButton *newChatButton;

API_AVAILABLE(ios(26.0))
static UIButton *makeButton(UIView *view, NSString *symbol, NSString *label,
                            bool left, CGFloat size, CGFloat inset, CGFloat top,
                            void (^pressed)(void)) {
    UIButtonConfiguration *config = [UIButtonConfiguration glassButtonConfiguration];
    config.cornerStyle = UIButtonConfigurationCornerStyleCapsule;
    config.contentInsets = NSDirectionalEdgeInsetsZero;
    config.image = [UIImage systemImageNamed:symbol withConfiguration:
        [UIImageSymbolConfiguration configurationWithPointSize:18 weight:UIImageSymbolWeightSemibold]];
    UIButton *button = [UIButton buttonWithConfiguration:config primaryAction:
        [UIAction actionWithHandler:^(__unused UIAction *action) { pressed(); }]];
    button.accessibilityLabel = label;
    button.translatesAutoresizingMaskIntoConstraints = NO;
    button.hidden = YES;
    // Install only the buttons, not a full-width overlay that would intercept Rune touches.
    [view addSubview:button];
    UILayoutGuide *safe = view.safeAreaLayoutGuide;
    [NSLayoutConstraint activateConstraints:@[
        [button.widthAnchor constraintEqualToConstant:size],
        [button.heightAnchor constraintEqualToConstant:size],
        [button.topAnchor constraintEqualToAnchor:safe.topAnchor constant:top],
        left ? [button.leftAnchor constraintEqualToAnchor:safe.leftAnchor constant:inset]
             : [button.rightAnchor constraintEqualToAnchor:safe.rightAnchor constant:-inset],
    ]];
    return button;
}
#endif

void neoism_mobile_header_attach(void *rawView, void (*press)(bool newChat),
                                 float size, float inset, float top) {
#if __IPHONE_OS_VERSION_MAX_ALLOWED >= 260000
    if (@available(iOS 26.0, *)) {
        UIView *view = (__bridge UIView *)rawView;
        [historyButton removeFromSuperview];
        [newChatButton removeFromSuperview];
        historyButton = makeButton(view, @"line.3.horizontal", @"Open chats", YES,
                                   size, inset, top, ^{ press(false); });
        newChatButton = makeButton(view, @"square.and.pencil", @"New chat", NO,
                                   size, inset, top, ^{ press(true); });
    }
#endif
}

bool neoism_mobile_header_update(bool visible, bool historyOpen, bool dark) {
#if __IPHONE_OS_VERSION_MAX_ALLOWED >= 260000
    UIButton *history = historyButton;
    UIButton *newChat = newChatButton;
    if (history && newChat) {
        history.hidden = !visible;
        newChat.hidden = !visible || historyOpen;
        if (visible) {
            UIUserInterfaceStyle style = dark ? UIUserInterfaceStyleDark : UIUserInterfaceStyleLight;
            if (history.overrideUserInterfaceStyle != style) {
                history.overrideUserInterfaceStyle = style;
                newChat.overrideUserInterfaceStyle = style;
            }
            NSString *label = historyOpen ? @"Close chats" : @"Open chats";
            if (![history.accessibilityLabel isEqualToString:label]) { history.accessibilityLabel = label; }
        }
        return visible;
    }
#endif
    return false;
}