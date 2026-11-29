// Render an app bundle's icon, as macOS draws it, for one appearance:
//   render-icon <App.app> <light|dark> <out.png> [size]
// Uses IconServices (private), which is what the Dock and Finder use, so the
// result has the system's shape and the .icon's appearance variant. Used by
// scripts/bundle.sh to ship a dark Dock icon that artty sets at runtime.
#import <AppKit/AppKit.h>
#include <dlfcn.h>
#include <objc/message.h>
@interface NSObject (IconServices)
- (id)initWithBundleURL:(NSURL *)url;
- (id)initWithSize:(CGSize)size scale:(CGFloat)scale;
- (id)prepareImageForDescriptor:(id)descriptor;
- (CGImageRef)CGImage;
@end
int main(int argc, char **argv) {
  @autoreleasepool {
    if (argc < 4) { fprintf(stderr, "usage: render-icon App.app light|dark out.png [size]\n"); return 2; }
    if (!dlopen("/System/Library/PrivateFrameworks/IconServices.framework/IconServices", RTLD_NOW)) return 1;
    CGFloat size = argc > 4 ? atof(argv[4]) : 512;
    id icon = [[NSClassFromString(@"ISBundleIcon") alloc] initWithBundleURL:[NSURL fileURLWithPath:@(argv[1])]];
    id d = [[NSClassFromString(@"ISImageDescriptor") alloc] initWithSize:CGSizeMake(size, size) scale:2];
    NSUInteger appearance = strcmp(argv[2], "dark") == 0 ? 1 : 0;
    ((void (*)(id, SEL, NSUInteger))objc_msgSend)(d, sel_registerName("setAppearance:"), appearance);
    ((void (*)(id, SEL, NSUInteger))objc_msgSend)(d, sel_registerName("setAppearanceVariant:"), 0);
    CGImageRef cg = [[icon prepareImageForDescriptor:d] CGImage];
    if (!cg) { fprintf(stderr, "render-icon: no image\n"); return 1; }
    NSData *png = [[[NSBitmapImageRep alloc] initWithCGImage:cg] representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
    return [png writeToFile:@(argv[3]) atomically:YES] ? 0 : 1;
  }
}
