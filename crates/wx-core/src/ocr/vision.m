#import <Foundation/Foundation.h>
#import <Vision/Vision.h>
#import <ImageIO/ImageIO.h>
#import <CoreImage/CoreImage.h>
#import <VideoToolbox/VideoToolbox.h>

static BOOL valid_dimensions(size_t width, size_t height) {
    return width > 0 && height > 0 && width <= 36000000 / height
        && width <= 16000 && height <= 16000;
}

static VNRecognizeTextRequest *text_request(void) {
    VNRecognizeTextRequest *request = [VNRecognizeTextRequest new];
    request.recognitionLevel = VNRequestTextRecognitionLevelAccurate;
    request.usesLanguageCorrection = YES;
    request.revision = VNRecognizeTextRequest.supportedRevisions.lastIndex;
    return request;
}

static NSArray<NSString *> *supported_languages(VNRecognizeTextRequest *request) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wunguarded-availability-new"
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    if ([request respondsToSelector:@selector(supportedRecognitionLanguagesAndReturnError:)]) {
        return [request supportedRecognitionLanguagesAndReturnError:nil];
    }
    return [VNRecognizeTextRequest supportedRecognitionLanguagesForTextRecognitionLevel:
            request.recognitionLevel revision:request.revision error:nil];
#pragma clang diagnostic pop
}

static char *json_copy(id object, size_t *length) {
    if (!object) return NULL;
    NSData *data = [NSJSONSerialization dataWithJSONObject:object options:0 error:nil];
    if (!data) return NULL;
    char *copy = malloc(data.length);
    if (!copy) return NULL;
    memcpy(copy, data.bytes, data.length);
    *length = data.length;
    return copy;
}

char *wx_vision_languages(size_t *length) {
    @autoreleasepool {
        @try {
            return json_copy(supported_languages(text_request()), length);
        } @catch (NSException *exception) {
            (void)exception;
            return NULL;
        }
    }
}

void wx_vision_free(char *json) {
    free(json);
}

static void decoded_frame(void *context, void *source, OSStatus status, VTDecodeInfoFlags flags,
                          CVImageBufferRef frame, CMTime pts, CMTime duration) {
    (void)source;
    (void)flags;
    (void)pts;
    (void)duration;
    if (status == noErr && frame) {
        CVPixelBufferRef *result = context;
        if (!*result) *result = CVPixelBufferRetain(frame);
    }
}

static CVPixelBufferRef decode_hevc(const uint8_t *bytes, size_t length,
                                    const uint8_t *const *parameters, const size_t *sizes, OSStatus *decoder_status) {
    CMVideoFormatDescriptionRef format = NULL;
    CMBlockBufferRef block = NULL;
    CMSampleBufferRef sample = NULL;
    VTDecompressionSessionRef session = NULL;
    CVPixelBufferRef frame = NULL;
    VTDecompressionOutputCallbackRecord callback = {decoded_frame, &frame};

    *decoder_status = CMVideoFormatDescriptionCreateFromHEVCParameterSets(
            NULL, 3, parameters, sizes, 4, NULL, &format);
    if (*decoder_status != noErr) goto done;
    CMVideoDimensions dimensions = CMVideoFormatDescriptionGetDimensions(format);
    if (!valid_dimensions(dimensions.width, dimensions.height)) goto done;
    if (CMBlockBufferCreateWithMemoryBlock(NULL, NULL, length, NULL, NULL, 0, length,
            kCMBlockBufferAssureMemoryNowFlag, &block) != noErr) goto done;
    if (CMBlockBufferReplaceDataBytes(bytes, block, 0, length) != noErr) goto done;
    if (CMSampleBufferCreateReady(NULL, block, format, 1, 0, NULL, 1, &length, &sample)
            != noErr) goto done;
    *decoder_status = VTDecompressionSessionCreate(NULL, format, NULL, NULL, &callback, &session);
    if (*decoder_status != noErr) goto done;

    OSStatus status = VTDecompressionSessionDecodeFrame(session, sample, 0, NULL, NULL);
    OSStatus drained = VTDecompressionSessionFinishDelayedFrames(session);
    OSStatus waited = VTDecompressionSessionWaitForAsynchronousFrames(session);
    *decoder_status = status != noErr ? status : (drained != noErr ? drained : waited);
    if (*decoder_status != noErr) {
        if (frame) CVPixelBufferRelease(frame);
        frame = NULL;
    }

done:
    if (session) {
        VTDecompressionSessionInvalidate(session);
        CFRelease(session);
    }
    if (sample) CFRelease(sample);
    if (block) CFRelease(block);
    if (format) CFRelease(format);
    return frame;
}

static VNImageRequestHandler *image_handler(NSData *data, uint32_t limit,
                                              size_t *width, size_t *height) {
    CGImageSourceRef source = CGImageSourceCreateWithData((__bridge CFDataRef)data, NULL);
    if (!source) return nil;
    @try {
        NSDictionary *properties = CFBridgingRelease(CGImageSourceCopyPropertiesAtIndex(source, 0, NULL));
        *width = [properties[(__bridge NSString *)kCGImagePropertyPixelWidth] unsignedIntegerValue];
        *height = [properties[(__bridge NSString *)kCGImagePropertyPixelHeight] unsignedIntegerValue];
        NSUInteger orientation = [properties[(__bridge NSString *)kCGImagePropertyOrientation] unsignedIntegerValue];
        if (!valid_dimensions(*width, *height) ||
                CGImageSourceGetStatusAtIndex(source, 0) != kCGImageStatusComplete) return nil;
        if (orientation <= 1 && MAX(*width, *height) <= limit) {
            return [[VNImageRequestHandler alloc] initWithData:data options:@{}];
        }

        NSDictionary *options = @{
            (__bridge NSString *)kCGImageSourceCreateThumbnailFromImageAlways: @YES,
            (__bridge NSString *)kCGImageSourceThumbnailMaxPixelSize: @(limit),
            (__bridge NSString *)kCGImageSourceCreateThumbnailWithTransform: @YES,
        };
        CGImageRef image = CGImageSourceCreateThumbnailAtIndex(source, 0, (__bridge CFDictionaryRef)options);
        if (!image) return nil;
        @try {
            if (orientation >= 5 && orientation <= 8) {
                size_t w = *width;
                *width = *height;
                *height = w;
            }
            return [[VNImageRequestHandler alloc] initWithCGImage:image options:@{}];
        } @finally {
            CGImageRelease(image);
        }
    } @finally {
        CFRelease(source);
    }
}

static VNImageRequestHandler *hevc_handler(const uint8_t *bytes, size_t len,
        const uint8_t *const *parameters, const size_t *sizes, uint32_t limit,
        size_t *width, size_t *height, OSStatus *decoder_status) {
    CVPixelBufferRef frame = decode_hevc(bytes, len, parameters, sizes, decoder_status);
    if (!frame) return nil;
    @try {
        *width = CVPixelBufferGetWidth(frame);
        *height = CVPixelBufferGetHeight(frame);
        if (!valid_dimensions(*width, *height)) return nil;
        double scale = (double)limit / MAX(*width, *height);
        if (scale >= 1) {
            return [[VNImageRequestHandler alloc] initWithCVPixelBuffer:frame options:@{}];
        }
        CIImage *image = [[CIImage alloc] initWithCVPixelBuffer:frame];
        image = [image imageByApplyingTransform:CGAffineTransformMakeScale(scale, scale)];
        return [[VNImageRequestHandler alloc] initWithCIImage:image options:@{}];
    } @finally {
        CVPixelBufferRelease(frame);
    }
}

static double unit(double value) {
    return fmin(1.0, fmax(0.0, value));
}

int wx_vision_recognize(const uint8_t *bytes, size_t len, const uint8_t *const *parameters,
                        const size_t *sizes, uint32_t limit, char **json, size_t *json_size,
                        OSStatus *decoder_status) {
    @autoreleasepool {
        @try {
            size_t width = 0, height = 0;
            VNImageRequestHandler *handler = parameters
                ? hevc_handler(bytes, len, parameters, sizes, limit, &width, &height, decoder_status)
                : image_handler([NSData dataWithBytesNoCopy:(void *)bytes length:len freeWhenDone:NO],
                                limit, &width, &height);
            if (!handler) {
                if (*decoder_status == kVTCouldNotFindVideoDecoderErr) return 3;
                if (*decoder_status == kVTVideoDecoderNotAvailableNowErr ||
                        *decoder_status == kVTVideoDecoderMalfunctionErr) return 4;
                return 1;
            }

            VNRecognizeTextRequest *request = text_request();
            NSArray<NSString *> *supported = supported_languages(request);
            NSMutableArray *languages = [NSMutableArray array];
            for (NSString *language in @[@"zh-Hans", @"en-US"]) {
                if ([supported containsObject:language]) [languages addObject:language];
            }
            if (languages.count > 0) request.recognitionLanguages = languages;
            if (![handler performRequests:@[request] error:nil]) return 2;

            NSMutableArray *boxes = [NSMutableArray array];
            for (VNRecognizedTextObservation *observation in request.results) {
                VNRecognizedText *candidate = [observation topCandidates:1].firstObject;
                if (!candidate.string.length) continue;
                CGRect rect = observation.boundingBox;
                uint32_t x = round(unit(CGRectGetMinX(rect)) * width);
                uint32_t y = round(unit(1.0 - CGRectGetMaxY(rect)) * height);
                uint32_t right = round(unit(CGRectGetMaxX(rect)) * width);
                uint32_t bottom = round(unit(1.0 - CGRectGetMinY(rect)) * height);
                [boxes addObject:@{@"x": @(x), @"y": @(y), @"width": @(right - x),
                    @"height": @(bottom - y), @"text": candidate.string,
                    @"confidence": @(candidate.confidence)}];
            }
            *json = json_copy(boxes, json_size);
            return *json ? 0 : 2;
        } @catch (NSException *exception) {
            (void)exception;
            return 2;
        }
    }
}
