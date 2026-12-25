#import <AVFoundation/AVFoundation.h>
#import <UIKit/UIKit.h>
#import <objc/runtime.h>

// Status codes shared with mobile_photo::camera_result.
typedef NS_ENUM(int32_t, NeoCameraStatus) {
    NeoCaptured, NeoCancelled, NeoDenied, NeoRestricted, NeoUnavailable, NeoEncodingFailed
};
typedef void (^NeoCameraReply)(NeoCameraStatus, NSData *);

bool neo_camera_phone(void) {
    return UIDevice.currentDevice.userInterfaceIdiom == UIUserInterfaceIdiomPhone;
}

@interface NeoCameraDelegate : NSObject <UIImagePickerControllerDelegate, UINavigationControllerDelegate>
@property(nonatomic, copy) NeoCameraReply reply;
@end

@implementation NeoCameraDelegate
- (void)imagePickerControllerDidCancel:(UIImagePickerController *)picker {
    NeoCameraReply reply = self.reply;
    self.reply = nil;
    [picker dismissViewControllerAnimated:YES completion:^{ reply(NeoCancelled, nil); }];
}

- (void)imagePickerController:(UIImagePickerController *)picker didFinishPickingMediaWithInfo:(NSDictionary *)info {
    UIImage *image = info[UIImagePickerControllerOriginalImage];
    NeoCameraReply reply = self.reply;
    self.reply = nil;
    [picker dismissViewControllerAnimated:YES completion:^{
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            @autoreleasepool {
                NSData *jpeg = image ? UIImageJPEGRepresentation(image, 0.9) : nil;
                reply(jpeg.length ? NeoCaptured : NeoEncodingFailed, jpeg);
            }
        });
    }];
}
@end

void neo_camera_present(UIViewController *root, NeoCameraReply reply) {
    AVAuthorizationStatus status = [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeVideo];
    if (status == AVAuthorizationStatusRestricted) return reply(NeoRestricted, nil);
    if (status == AVAuthorizationStatusDenied) return reply(NeoDenied, nil);
    if (!root.viewIfLoaded.window.isKeyWindow || root.presentedViewController ||
        ![UIImagePickerController isSourceTypeAvailable:UIImagePickerControllerSourceTypeCamera]) {
        return reply(NeoUnavailable, nil);
    }
    if (status == AVAuthorizationStatusNotDetermined) {
        [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo completionHandler:^(BOOL granted) {
            dispatch_async(dispatch_get_main_queue(), ^{
                if (granted) neo_camera_present(root, reply);
                else reply(NeoDenied, nil);
            });
        }];
        return;
    }
    if (status != AVAuthorizationStatusAuthorized) return reply(NeoUnavailable, nil);

    UIImagePickerController *picker = [UIImagePickerController new];
    picker.sourceType = UIImagePickerControllerSourceTypeCamera;
    picker.mediaTypes = @[@"public.image"];
    picker.cameraCaptureMode = UIImagePickerControllerCameraCaptureModePhoto;
    picker.modalPresentationStyle = UIModalPresentationFullScreen;
    NeoCameraDelegate *delegate = [NeoCameraDelegate new];
    delegate.reply = reply;
    picker.delegate = delegate;
    // UIKit's delegate reference is weak. Keep it alive exactly as long as the picker.
    static char key;
    objc_setAssociatedObject(picker, &key, delegate, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    [root presentViewController:picker animated:YES completion:nil];
}