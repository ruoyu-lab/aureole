// 框架的分享扩展（打包设置的 share-target）：在系统的分享面板里选了这个应用时运行。
// 把分享的文字、网址、文件放进和应用共用的应用组目录 AureoleShared/<编号>/（文件在 <第几个>/<原来的名字>），
// 最后写 manifest.plist（text、files），
// 然后关掉面板；应用回到前面时取走，交给 App::on_open（来源是分享）。
// 打包工具用 Xcode 的 clang 编译它，入口是系统的 NSExtensionMain；应用组的名字在扩展的 Info.plist 的 AureoleAppGroup 里。

#import <UIKit/UIKit.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>

@interface AureoleShareViewController : UIViewController
@end

@implementation AureoleShareViewController {
    NSMutableArray<NSString *> *_texts;
    NSMutableArray<NSString *> *_files;
    NSURL *_box;
    NSUInteger _next;
}

- (void)viewDidLoad {
    [super viewDidLoad];
    self.view.backgroundColor = UIColor.clearColor;
    _texts = [NSMutableArray array];
    _files = [NSMutableArray array];
    [self collect];
}

/// 这次分享的目录：应用组里的 AureoleShared/<编号>/
- (NSURL *)makeBox {
    NSString *group = [NSBundle.mainBundle objectForInfoDictionaryKey:@"AureoleAppGroup"];
    NSURL *container = group ? [NSFileManager.defaultManager containerURLForSecurityApplicationGroupIdentifier:group] : nil;
    if (!container) {
        return nil;
    }
    NSURL *box = [[container URLByAppendingPathComponent:@"AureoleShared" isDirectory:YES] URLByAppendingPathComponent:NSUUID.UUID.UUIDString isDirectory:YES];
    if (![NSFileManager.defaultManager createDirectoryAtURL:box withIntermediateDirectories:YES attributes:nil error:nil]) {
        return nil;
    }
    return box;
}

/// 系统给的文件只在回调里有效：拷进来，每个放进自己的序号目录，名字不变
- (void)keepFile:(NSURL *)url {
    if (!url) {
        return;
    }
    @synchronized (self) {
        NSString *slot = [NSString stringWithFormat:@"%lu", (unsigned long)_next++];
        NSString *name = [slot stringByAppendingPathComponent:url.lastPathComponent.length > 0 ? url.lastPathComponent : @"file"];
        NSURL *target = [_box URLByAppendingPathComponent:name];
        [NSFileManager.defaultManager createDirectoryAtURL:[_box URLByAppendingPathComponent:slot isDirectory:YES] withIntermediateDirectories:YES attributes:nil error:nil];
        if ([NSFileManager.defaultManager copyItemAtURL:url toURL:target error:nil]) {
            [_files addObject:name];
        }
    }
}

- (void)keepText:(NSString *)text {
    if (text.length == 0) {
        return;
    }
    @synchronized (self) {
        [_texts addObject:text];
    }
}

- (void)collect {
    _box = [self makeBox];
    if (!_box) {
        [self.extensionContext cancelRequestWithError:[NSError errorWithDomain:@"aureole.share" code:1 userInfo:nil]];
        return;
    }
    dispatch_group_t pending = dispatch_group_create();
    for (NSExtensionItem *item in self.extensionContext.inputItems) {
        for (NSItemProvider *provider in item.attachments) {
            dispatch_group_enter(pending);
            if ([provider canLoadObjectOfClass:NSURL.class] && ![provider hasItemConformingToTypeIdentifier:UTTypeFileURL.identifier]) {
                [provider loadObjectOfClass:NSURL.class completionHandler:^(id<NSItemProviderReading> value, NSError *error) {
                    [self keepText:((NSURL *)value).absoluteString];
                    dispatch_group_leave(pending);
                }];
            } else if ([provider canLoadObjectOfClass:NSString.class] && [provider hasItemConformingToTypeIdentifier:UTTypePlainText.identifier]) {
                [provider loadObjectOfClass:NSString.class completionHandler:^(id<NSItemProviderReading> value, NSError *error) {
                    [self keepText:(NSString *)value];
                    dispatch_group_leave(pending);
                }];
            } else {
                // 图片、文件：拿系统给的文件
                NSString *type = provider.registeredTypeIdentifiers.firstObject ?: UTTypeData.identifier;
                [provider loadFileRepresentationForTypeIdentifier:type completionHandler:^(NSURL *url, NSError *error) {
                    [self keepFile:url];
                    dispatch_group_leave(pending);
                }];
            }
        }
        // 分享面板里用户写的话（有的应用分享页面时把标题放在这里）
        if (item.attributedContentText.length > 0 && item.attachments.count == 0) {
            [self keepText:item.attributedContentText.string];
        }
    }
    dispatch_group_notify(pending, dispatch_get_main_queue(), ^{
        NSDictionary *manifest = @{@"text": [self->_texts componentsJoinedByString:@"\n"], @"files": [self->_files copy]};
        // 先写临时的再改名：应用只认写完了的
        NSURL *partial = [self->_box URLByAppendingPathComponent:@"manifest.partial"];
        NSURL *finished = [self->_box URLByAppendingPathComponent:@"manifest.plist"];
        if ([manifest writeToURL:partial error:nil]) {
            [NSFileManager.defaultManager moveItemAtURL:partial toURL:finished error:nil];
        }
        [self.extensionContext completeRequestReturningItems:@[] completionHandler:nil];
    });
}

@end
