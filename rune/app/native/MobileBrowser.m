#import <UIKit/UIKit.h>
#import <SafariServices/SafariServices.h>

// UIKit owns the view. Binding it weakly does not keep a closed window alive.
static __weak UIView *chatView;

void neoism_mobile_browser_attach(void *rawView) {
    if (NSThread.isMainThread) chatView = (__bridge UIView *)rawView;
}

// Result codes are deliberately URL-free, including exception paths. Rust shows a notice.
int neoism_mobile_browser_open(const char *rawURL) {
    if (!NSThread.isMainThread) return 4;
    @autoreleasepool {
        NSString *text = rawURL ? [NSString stringWithUTF8String:rawURL] : nil;
        NSURLComponents *parts = text ? [NSURLComponents componentsWithString:text] : nil;
        NSString *scheme = parts.scheme.lowercaseString;
        if ((![scheme isEqualToString:@"https"] && ![scheme isEqualToString:@"http"])
            || !parts.host.length || parts.user.length || parts.password != nil) return 1;
        NSURL *url = parts.URL;
        if (!url) return 1;

        UIWindow *window = chatView.window;
        if (!window || !window.windowScene || window.hidden || !window.isKeyWindow
            || window.windowScene.activationState != UISceneActivationStateForegroundActive) return 2;
        UIViewController *presenter = window.rootViewController;
        if (!presenter || presenter.viewIfLoaded.window != window) return 2;
        // Don't stack browsers or present over a picker, alert, or an in-flight transition.
        // A dismissed Safari controller may remain alive in UIKit (or a debugger).
        // Object lifetime is not presentation state; it must not prevent reopening.
        if (presenter.presentedViewController || presenter.isBeingPresented
            || presenter.isBeingDismissed || presenter.transitionCoordinator) return 3;

        @try {
            SFSafariViewController *controller = [[SFSafariViewController alloc] initWithURL:url];
            controller.dismissButtonStyle = SFSafariViewControllerDismissButtonStyleDone;
            [presenter presentViewController:controller animated:YES completion:nil];
            // UIKit can refuse presentation without throwing. Don't claim success then.
            if (controller.presentingViewController != presenter) {
                return 4;
            }
            return 0;
        } @catch (__unused NSException *exception) {
            return 4;
        }
    }
}