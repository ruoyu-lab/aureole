// Aureole 应用的 Android 活动：打包工具把它编进每个应用。
// 只做系统和框架之间的转交：表面、触摸、按键、输入法、让开的边、深浅色和生命周期经 JNI 交给框架
// （框架的主线程在库里自己起，应用的 main 跑在那里），框架经 aureole 开头的方法回来调系统。
package org.aureole;

import android.app.Activity;
import android.app.AlertDialog;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.res.AssetManager;
import android.content.res.Configuration;
import android.graphics.Color;
import android.graphics.ImageFormat;
import android.graphics.Matrix;
import android.graphics.RectF;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.Image;
import android.media.ImageReader;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.hardware.biometrics.BiometricManager;
import android.hardware.biometrics.BiometricPrompt;
import android.location.Location;
import android.location.LocationListener;
import android.location.LocationManager;
import android.os.Build;
import android.os.CancellationSignal;
import android.os.Bundle;
import android.os.FileObserver;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.ParcelFileDescriptor;
import android.os.PowerManager;
import android.os.SystemClock;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import android.provider.Settings;
import android.text.InputType;
import android.text.TextUtils;
import android.util.Log;
import android.view.Choreographer;
import android.view.Display;
import android.view.HapticFeedbackConstants;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.SurfaceHolder;
import android.view.Surface;
import android.view.SurfaceView;
import android.view.TextureView;
import android.util.Size;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsAnimation;
import android.view.WindowInsetsController;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;
import android.view.WindowManager;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.ExtractedText;
import android.view.inputmethod.ExtractedTextRequest;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;
import android.webkit.ConsoleMessage;
import android.webkit.JavascriptInterface;
import android.webkit.WebChromeClient;
import android.webkit.MimeTypeMap;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import java.io.ByteArrayInputStream;

import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.security.KeyStore;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

public class AureoleActivity extends Activity {
    /// 最新建的活动。系统有时先建好新活动、再拆旧活动（同一个进程里两个实例重叠），
    /// 旧活动的生命周期、焦点、让开的边和表面都不再交给框架，只有它的表面没了还要交（框架据此确认不再碰那个表面）
    private static AureoleActivity current;
    /// 应用的目录交给框架了没有（进程里只一次，活动重建时不再做）
    private static boolean dirsReady;
    /// 打包时带上的资源在 APK 里的位置（打包工具放的，见 `RESOURCE_ASSETS`）
    private static final String RESOURCE_ASSETS = "aureole-resources";
    private AureoleView view;
    /// 画面和盖在上面的原生视图的布局
    private FrameLayout root;
    private InputMethodManager imm;

    // ---- 框架这边（库里的 Java_org_aureole_AureoleActivity_*） ----
    static native void nativeDirs(String files, String cache, String resources);
    static native void nativeFileDialogDone(int id, String[] paths);
    static native void nativeBiometricDone(int id, int code, String message);
    static native void nativeLocation(int id, int code, String message, double latitude, double longitude, double accuracy,
        double altitude, double altitudeAccuracy, double heading, double speed, double timestamp);
    static native void nativeVsync(long frameTimeNanos, long presentNanos);
    static native void nativeNotification(int id, int action, String data, boolean current);
    static native void nativeCreate(AureoleActivity activity, float density, boolean dark, boolean reduceMotion, float refresh);
    static native void nativeConfig(float density, boolean dark, boolean reduceMotion, float refresh);
    static native boolean nativeSurfaceChanged(long generation, Object surface, int width, int height);
    static native void nativeSurfaceDestroyed(long generation);
    static native void nativeInsets(float top, float right, float bottom, float left, float keyboard);
    static native void nativeTouch(int phase, int count, float[] points);
    static native boolean nativeKey(boolean down, int code, int unicode, int meta, int repeat);
    static native void nativeBack();
    static native void nativeFocus(boolean focused);
    static native void nativeLifecycle(int event);
    static native void nativeOpenUrl(String url, boolean launch);
    static native void nativeShared(String text, String[] paths);
    static native long nativeImeSession();
    static native boolean nativeImeCompose(long session, String text);
    static native boolean nativeImeCommit(long session, String text);
    static native boolean nativeImeFinish(long session);
    static native boolean nativeImeDelete(long session, int before, int after, boolean codePoints);
    static native boolean nativeImeSelect(long session, int start, int end);
    static native boolean nativeImeRegion(long session, int start, int end);
    static native boolean nativeImeEnter(long session);
    static native boolean nativeImeBackspace(long session);
    static native String nativeImeTextBefore(long session, int n);
    static native String nativeImeTextAfter(long session, int n);
    static native String nativeImeSelectedText(long session);
    static native int[] nativeImeState(long session);
    static native String nativeImeText(long session);

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        current = this;
        if (!dirsReady) {
            System.loadLibrary("__AUREOLE_LIBRARY__");
            File files = getFilesDir();
            nativeDirs(files.getPath(), getCacheDir().getPath(), new File(files, RESOURCE_ASSETS).getPath());
            dirsReady = true;
        }
        imm = (InputMethodManager) getSystemService(Context.INPUT_METHOD_SERVICE);
        Window window = getWindow();
        // 铺满全屏、画到状态栏和导航栏后面：让开的边由框架按安全区自己让
        if (Build.VERSION.SDK_INT >= 30) {
            window.setDecorFitsSystemWindows(false);
        } else {
            window.getDecorView().setSystemUiVisibility(View.SYSTEM_UI_FLAG_LAYOUT_STABLE | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN);
        }
        window.setStatusBarColor(Color.TRANSPARENT);
        window.setNavigationBarColor(Color.TRANSPARENT);
        if (Build.VERSION.SDK_INT >= 28) {
            WindowManager.LayoutParams params = window.getAttributes();
            params.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            window.setAttributes(params);
        }
        preferHighestRefreshRate(window);
        view = new AureoleView(this);
        // 框架的画面在底下，盖在上面的原生视图（手机上的页面视图）放在同一个布局里
        root = new FrameLayout(this);
        root.addView(view, new FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, FrameLayout.LayoutParams.MATCH_PARENT));
        Configuration config = getResources().getConfiguration();
        nativeCreate(this, density(), isDark(config), reduceMotion(), refreshRate());
        setContentView(root);
        view.requestFocus();
        if (Build.VERSION.SDK_INT >= 33) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(0, AureoleActivity::nativeBack);
        }
        aureoleSetDarkBars(isDark(config));
        openUrlOf(getIntent(), true);
        sharedOf(getIntent());
        notificationOf(getIntent());
    }

    /// 在框架线程上准备只读资源。完整拷贝并发布以后才进入应用 main。
    public void aureolePrepareResources() throws IOException {
        File files = getFilesDir();
        File resources = new File(files, RESOURCE_ASSETS);
        File stampFile = new File(files, RESOURCE_ASSETS + ".stamp");
        String stamp = "";
        try {
            PackageInfo info = getPackageManager().getPackageInfo(getPackageName(), 0);
            stamp = Long.toString(info.lastUpdateTime);
        } catch (PackageManager.NameNotFoundException e) {
            // 拿不到时每次都解压
        }
        if (!stamp.isEmpty() && resources.isDirectory() && stamp.equals(readText(stampFile))) return;
        File staged = new File(files, RESOURCE_ASSETS + ".staging");
        deleteTree(staged);
        copyAssets(getAssets(), RESOURCE_ASSETS, staged);
        deleteTree(resources);
        if (!staged.renameTo(resources)) throw new IOException("无法发布应用资源目录");
        writeText(stampFile, stamp);
    }

    /// 系统的启动统计需要等到应用真正提交了第一帧。
    public void aureoleFirstFrame() {
        runOnUiThread(() -> {
            if (isCurrent(this) && !isFinishing()) reportFullyDrawn();
        });
    }

    /// 把 APK 里 `path` 下的东西拷到 `to`（文件夹递归；AssetManager 对文件列出来是空的）
    private static void copyAssets(AssetManager assets, String path, File to) throws IOException {
        String[] names = assets.list(path);
        if (names != null && names.length > 0) {
            if (!to.isDirectory() && !to.mkdirs()) {
                throw new IOException("建不了 " + to);
            }
            for (String name : names) {
                copyAssets(assets, path + "/" + name, new File(to, name));
            }
            return;
        }
        if (path.equals(RESOURCE_ASSETS)) {
            if (!to.isDirectory() && !to.mkdirs()) throw new IOException("建不了 " + to);
            return;
        }
        byte[] buffer = new byte[64 * 1024];
        try (InputStream in = assets.open(path); OutputStream out = new FileOutputStream(to)) {
            for (int n; (n = in.read(buffer)) > 0; ) {
                out.write(buffer, 0, n);
            }
        }
    }

    private static void deleteTree(File file) {
        File[] children = file.listFiles();
        if (children != null) {
            for (File child : children) {
                deleteTree(child);
            }
        }
        file.delete();
    }

    private static String readText(File file) {
        try (InputStream in = new FileInputStream(file)) {
            byte[] bytes = new byte[(int) file.length()];
            int read = in.read(bytes);
            return new String(bytes, 0, Math.max(read, 0), StandardCharsets.UTF_8);
        } catch (IOException e) {
            return "";
        }
    }

    private static void writeText(File file, String text) throws IOException {
        try (OutputStream out = new FileOutputStream(file)) {
            out.write(text.getBytes(StandardCharsets.UTF_8));
        }
    }

    /// 点了应用登记的自定义协议的链接：交给框架（`App::on_open`）
    private static void openUrlOf(Intent intent, boolean launch) {
        Uri data = intent != null ? intent.getData() : null;
        if (data != null && Intent.ACTION_VIEW.equals(intent.getAction())) {
            nativeOpenUrl(data.toString(), launch);
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        openUrlOf(intent, false);
        notificationOf(intent);
        sharedOf(intent);
    }

    /// 别的应用分享过来的（打包设置的 share-target 声明了收哪些）：文字原样，文件拷进缓存目录，交给框架（`App::on_open`）
    @SuppressWarnings("deprecation")
    private void sharedOf(Intent intent) {
        String action = intent != null ? intent.getAction() : null;
        if (!Intent.ACTION_SEND.equals(action) && !Intent.ACTION_SEND_MULTIPLE.equals(action)) {
            return;
        }
        CharSequence text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT);
        List<Uri> streams = new ArrayList<>();
        if (Intent.ACTION_SEND.equals(action)) {
            Uri stream = Build.VERSION.SDK_INT >= 33 ? intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri.class) : intent.getParcelableExtra(Intent.EXTRA_STREAM);
            if (stream != null) {
                streams.add(stream);
            }
        } else {
            List<Uri> list = Build.VERSION.SDK_INT >= 33 ? intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri.class) : intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM);
            if (list != null) {
                streams.addAll(list);
            }
        }
        // 处理过了：活动重建时不再交一次
        setIntent(new Intent(this, AureoleActivity.class));
        String shared = text != null ? text.toString() : null;
        String folder = "aureole-shared/" + System.currentTimeMillis();
        // 拷文件可能要一会儿：不占界面线程
        new Thread(() -> nativeShared(shared, copyUris(this, folder, streams)), "aureole-shared").start();
    }

    private float density() {
        return getResources().getDisplayMetrics().density;
    }

    private static boolean isDark(Configuration config) {
        return (config.uiMode & Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES;
    }

    /// 系统设置里关掉了动画（动画时长缩放是 0）
    private boolean reduceMotion() {
        return Settings.Global.getFloat(getContentResolver(), Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f;
    }

    private Display display() {
        return Build.VERSION.SDK_INT >= 30 ? getDisplay() : getWindowManager().getDefaultDisplay();
    }

    private float refreshRate() {
        Display display = display();
        return display != null ? display.getRefreshRate() : 60f;
    }

    /// 选同一分辨率下刷新率最高的显示模式（120Hz 的屏上跑 120 帧）
    private void preferHighestRefreshRate(Window window) {
        Display display = display();
        if (display == null) {
            return;
        }
        Display.Mode current = display.getMode();
        Display.Mode best = current;
        for (Display.Mode mode : display.getSupportedModes()) {
            if (mode.getPhysicalWidth() == current.getPhysicalWidth() && mode.getPhysicalHeight() == current.getPhysicalHeight()
                    && mode.getRefreshRate() > best.getRefreshRate()) {
                best = mode;
            }
        }
        WindowManager.LayoutParams params = window.getAttributes();
        params.preferredDisplayModeId = best.getModeId();
        window.setAttributes(params);
    }

    static boolean isCurrent(Context context) {
        return context == current;
    }

    private void lifecycle(int event) {
        if (isCurrent(this)) {
            nativeLifecycle(event);
        }
    }

    @Override
    public void onConfigurationChanged(Configuration config) {
        super.onConfigurationChanged(config);
        if (!isCurrent(this)) {
            return;
        }
        nativeConfig(density(), isDark(config), reduceMotion(), refreshRate());
    }

    @Override
    protected void onStart() {
        super.onStart();
        lifecycle(0);
    }

    @Override
    protected void onResume() {
        super.onResume();
        lifecycle(1);
    }

    @Override
    protected void onPause() {
        lifecycle(2);
        super.onPause();
    }

    @Override
    protected void onStop() {
        lifecycle(3);
        super.onStop();
    }

    @Override
    protected void onDestroy() {
        lifecycle(4);
        if (current == this) {
            current = null;
        }
        super.onDestroy();
    }

    @Override
    public void onLowMemory() {
        super.onLowMemory();
        lifecycle(5);
    }

    @Override
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        if (level >= TRIM_MEMORY_RUNNING_LOW && level != TRIM_MEMORY_UI_HIDDEN) {
            lifecycle(5);
        }
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (isCurrent(this)) {
            nativeFocus(focused);
        }
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onBackPressed() {
        // Android 13 起走上面登记的返回回调；更早的系统走这里
        nativeBack();
    }

    // ---- 框架回来调系统（可能在框架的线程上：要碰视图的转到界面线程） ----

    private ClipData primaryClip() {
        ClipboardManager clipboard = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        ClipData clip = clipboard != null ? clipboard.getPrimaryClip() : null;
        return clip != null && clip.getItemCount() > 0 ? clip : null;
    }

    /// 剪贴板里的文字：第一个带文字的项；只有内容地址时不算文字
    public String aureoleClipboardText() {
        ClipData clip = primaryClip();
        if (clip == null) {
            return null;
        }
        for (int i = 0; i < clip.getItemCount(); i++) {
            ClipData.Item item = clip.getItemAt(i);
            if (item.getText() != null) {
                return item.getText().toString();
            }
            if (item.getUri() == null && item.getIntent() == null) {
                CharSequence text = item.coerceToText(this);
                if (text != null) {
                    return text.toString();
                }
            }
        }
        return null;
    }

    /// 剪贴板里有什么：1 文字，2 图片，4 文件（内容地址）
    public int aureoleClipboardFormats() {
        ClipData clip = primaryClip();
        if (clip == null) {
            return 0;
        }
        int formats = 0;
        for (int i = 0; i < clip.getItemCount(); i++) {
            ClipData.Item item = clip.getItemAt(i);
            if (item.getText() != null) {
                formats |= 1;
            }
            if (item.getUri() != null) {
                formats |= 4;
                String type = getContentResolver().getType(item.getUri());
                if (type != null && type.startsWith("image/")) {
                    formats |= 2;
                }
            }
        }
        return formats;
    }

    /// 剪贴板里第一张图片：解码以后存成 PNG 放进缓存目录，交出路径（框架读完删掉）
    public String aureoleClipboardImage() {
        ClipData clip = primaryClip();
        if (clip == null) {
            return null;
        }
        for (int i = 0; i < clip.getItemCount(); i++) {
            Uri uri = clip.getItemAt(i).getUri();
            String type = uri != null ? getContentResolver().getType(uri) : null;
            if (type == null || !type.startsWith("image/")) {
                continue;
            }
            try (InputStream in = getContentResolver().openInputStream(uri)) {
                Bitmap bitmap = in != null ? BitmapFactory.decodeStream(in) : null;
                if (bitmap == null) {
                    continue;
                }
                File dir = new File(getCacheDir(), "aureole-pasted");
                dir.mkdirs();
                File out = File.createTempFile("image", ".png", dir);
                try (OutputStream stream = new FileOutputStream(out)) {
                    bitmap.compress(Bitmap.CompressFormat.PNG, 100, stream);
                }
                return out.getPath();
            } catch (IOException | SecurityException e) {
                Log.w("aureole", "读不了剪贴板里的图片", e);
            }
        }
        return null;
    }

    /// 剪贴板里的文件（内容地址）：拷进缓存目录（`aureole-pasted/<序号>/<文件名>`），交出路径
    public String[] aureoleClipboardFiles() {
        ClipData clip = primaryClip();
        List<Uri> uris = new ArrayList<>();
        for (int i = 0; clip != null && i < clip.getItemCount(); i++) {
            if (clip.getItemAt(i).getUri() != null) {
                uris.add(clip.getItemAt(i).getUri());
            }
        }
        List<String> paths = new ArrayList<>();
        for (int i = 0; i < uris.size(); i++) {
            File dir = new File(getCacheDir(), "aureole-pasted/" + System.nanoTime() + "-" + i);
            File file = new File(dir, displayName(this, uris.get(i), "file"));
            try (InputStream in = getContentResolver().openInputStream(uris.get(i))) {
                if (in == null || (!dir.isDirectory() && !dir.mkdirs())) {
                    throw new IOException("打不开 " + uris.get(i));
                }
                try (OutputStream out = new FileOutputStream(file)) {
                    copy(in, out);
                }
                paths.add(file.getPath());
            } catch (IOException | SecurityException e) {
                Log.w("aureole", "拷不了剪贴板里的文件", e);
            }
        }
        return paths.toArray(new String[0]);
    }

    public void aureoleSetClipboardText(String text) {
        aureoleSetClipboard(text, new String[0]);
    }

    /// 放进剪贴板：文件（图片也是一个文件）经内容地址给别的应用，文字另放一项。都没有时清空
    public void aureoleSetClipboard(String text, String[] paths) {
        ClipboardManager clipboard = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
        if (clipboard == null) {
            return;
        }
        ClipData clip = null;
        for (String path : paths) {
            Uri uri = Files.uriFor(this, path);
            if (uri == null) {
                continue;
            }
            if (clip == null) {
                clip = ClipData.newUri(getContentResolver(), new File(path).getName(), uri);
            } else {
                clip.addItem(getContentResolver(), new ClipData.Item(uri));
            }
        }
        if (text != null) {
            if (clip == null) {
                clip = ClipData.newPlainText("text", text);
            } else {
                clip.addItem(new ClipData.Item(text));
            }
        }
        if (clip == null) {
            if (Build.VERSION.SDK_INT >= 28) {
                clipboard.clearPrimaryClip();
            } else {
                clipboard.setPrimaryClip(ClipData.newPlainText("", ""));
            }
            return;
        }
        clipboard.setPrimaryClip(clip);
    }

    /// 把应用的文件经内容地址交给别的应用（剪贴板、分享、相机拍好放的位置）。
    /// 只给应用私有的文件目录、缓存目录里的文件；别处的先拷进缓存目录（[`uriFor`]）。地址是
    /// `content://<包名>.aureole.files/f/<绝对路径>`，别的应用拿到的只是打开它的权限（随剪贴板、分享的意图授予）
    public static final class Files extends ContentProvider {
        static String authority(Context context) {
            return context.getPackageName() + ".aureole.files";
        }

        /// `path` 的内容地址；不在应用目录里时先拷进缓存目录。拷不了时是 null
        static Uri uriFor(Context context, String path) {
            File file = new File(path);
            if (!inAppDirs(context, file)) {
                File dir = new File(context.getCacheDir(), "aureole-shared/" + System.nanoTime());
                File copied = new File(dir, file.getName());
                try (InputStream in = new FileInputStream(file); OutputStream out = new FileOutputStream(mkdirs(dir, copied))) {
                    copy(in, out);
                } catch (IOException e) {
                    Log.w("aureole", "拷不了要交出去的文件 " + path, e);
                    return null;
                }
                file = copied;
            }
            Uri.Builder builder = new Uri.Builder().scheme("content").authority(authority(context)).appendPath("f");
            for (String segment : file.getAbsolutePath().split("/")) {
                if (!segment.isEmpty()) {
                    builder.appendPath(segment);
                }
            }
            return builder.build();
        }

        private static File mkdirs(File dir, File file) throws IOException {
            if (!dir.isDirectory() && !dir.mkdirs()) {
                throw new IOException("建不了 " + dir);
            }
            return file;
        }

        private static boolean inAppDirs(Context context, File file) {
            try {
                String path = file.getCanonicalPath();
                for (File root : new File[] {context.getFilesDir(), context.getCacheDir()}) {
                    String base = root.getCanonicalPath() + "/";
                    if (path.startsWith(base)) {
                        return true;
                    }
                }
            } catch (IOException e) {
                return false;
            }
            return false;
        }

        /// 地址对应的文件；不在应用目录里（`..` 这类）时是 null
        private File fileOf(Uri uri) {
            List<String> segments = uri.getPathSegments();
            if (segments.size() < 2 || !"f".equals(segments.get(0))) {
                return null;
            }
            File file = new File("/" + TextUtils.join("/", segments.subList(1, segments.size())));
            return inAppDirs(getContext(), file) ? file : null;
        }

        @Override
        public boolean onCreate() {
            return true;
        }

        @Override
        public String getType(Uri uri) {
            File file = fileOf(uri);
            String name = file != null ? file.getName() : "";
            int dot = name.lastIndexOf('.');
            String type = dot >= 0 ? MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substring(dot + 1).toLowerCase(Locale.ROOT)) : null;
            return type != null ? type : "application/octet-stream";
        }

        @Override
        public ParcelFileDescriptor openFile(Uri uri, String mode) throws java.io.FileNotFoundException {
            File file = fileOf(uri);
            if (file == null) {
                throw new java.io.FileNotFoundException(uri.toString());
            }
            return ParcelFileDescriptor.open(file, ParcelFileDescriptor.parseMode(mode));
        }

        @Override
        public Cursor query(Uri uri, String[] projection, String selection, String[] selectionArgs, String sortOrder) {
            File file = fileOf(uri);
            String[] columns = projection != null ? projection : new String[] {OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE};
            MatrixCursor cursor = new MatrixCursor(columns);
            if (file == null) {
                return cursor;
            }
            Object[] row = new Object[columns.length];
            for (int i = 0; i < columns.length; i++) {
                if (OpenableColumns.DISPLAY_NAME.equals(columns[i])) {
                    row[i] = file.getName();
                } else if (OpenableColumns.SIZE.equals(columns[i])) {
                    row[i] = file.length();
                }
            }
            cursor.addRow(row);
            return cursor;
        }

        @Override
        public Uri insert(Uri uri, ContentValues values) {
            throw new UnsupportedOperationException();
        }

        @Override
        public int delete(Uri uri, String selection, String[] selectionArgs) {
            return 0;
        }

        @Override
        public int update(Uri uri, ContentValues values, String selection, String[] selectionArgs) {
            return 0;
        }
    }

    public boolean aureoleOpenUrl(String url) {
        try {
            Intent intent = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
            intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            startActivity(intent);
            return true;
        } catch (ActivityNotFoundException | SecurityException e) {
            return false;
        }
    }

    /// 触感：0 轻、1 中、2 重、3 选择、4 成功、5 警告、6 错误
    /// 屏幕常亮：窗口的常亮标志
    public void aureoleKeepAwake(boolean on) {
        runOnUiThread(() -> {
            if (on) {
                getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            } else {
                getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            }
        });
    }

    /// 屏幕方向：0 跟着设备，1 竖着，2 横着（竖、横都按传感器在正反两个方向里转）
    public void aureoleOrientation(int how) {
        runOnUiThread(() -> {
            int requested;
            switch (how) {
                case 1: requested = ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT; break;
                case 2: requested = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE; break;
                default: requested = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED; break;
            }
            setRequestedOrientation(requested);
        });
    }

    // ---- 安全存储：Keystore 里的 AES 密钥（不能导出）加密，密文和随机数存在应用的私有设置里 ----

    private static final String SECRET_KEY = "aureole.secrets";

    private SharedPreferences secretStore() {
        return getSharedPreferences(SECRET_KEY, MODE_PRIVATE);
    }

    private static SecretKey secretKey() throws Exception {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        if (store.containsAlias(SECRET_KEY)) {
            return ((KeyStore.SecretKeyEntry) store.getEntry(SECRET_KEY, null)).getSecretKey();
        }
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
        generator.init(new KeyGenParameterSpec.Builder(SECRET_KEY, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build());
        return generator.generateKey();
    }

    /// 没有这一条时是 null
    public synchronized byte[] aureoleSecretRead(String key) throws Exception {
        String stored = secretStore().getString(key, null);
        if (stored == null) {
            return null;
        }
        byte[] sealed = Base64.decode(stored, Base64.NO_WRAP);
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.DECRYPT_MODE, secretKey(), new GCMParameterSpec(128, sealed, 0, 12));
        return cipher.doFinal(sealed, 12, sealed.length - 12);
    }

    public synchronized void aureoleSecretWrite(String key, byte[] value) throws Exception {
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.ENCRYPT_MODE, secretKey());
        byte[] iv = cipher.getIV();
        byte[] body = cipher.doFinal(value);
        byte[] sealed = new byte[iv.length + body.length];
        System.arraycopy(iv, 0, sealed, 0, iv.length);
        System.arraycopy(body, 0, sealed, iv.length, body.length);
        if (!secretStore().edit().putString(key, Base64.encodeToString(sealed, Base64.NO_WRAP)).commit()) {
            throw new IllegalStateException("安全存储写不进去");
        }
    }

    public synchronized void aureoleSecretDelete(String key) {
        secretStore().edit().remove(key).commit();
    }

    // ---- 生物识别：系统的 BiometricPrompt（Android 9 起） ----

    /// 能用的生物识别：0 没有，1 面容，2 指纹，3 虹膜，4 别的
    public int aureoleBiometricKind() {
        if (Build.VERSION.SDK_INT < 28) {
            return 0;
        }
        if (Build.VERSION.SDK_INT >= 29) {
            BiometricManager manager = getSystemService(BiometricManager.class);
            int status = Build.VERSION.SDK_INT >= 30
                ? manager.canAuthenticate(BiometricManager.Authenticators.BIOMETRIC_STRONG | BiometricManager.Authenticators.BIOMETRIC_WEAK)
                : manager.canAuthenticate();
            if (status != BiometricManager.BIOMETRIC_SUCCESS) {
                return 0;
            }
        }
        PackageManager packages = getPackageManager();
        if (packages.hasSystemFeature(PackageManager.FEATURE_FINGERPRINT)) {
            return 2;
        }
        if (Build.VERSION.SDK_INT >= 29 && packages.hasSystemFeature(PackageManager.FEATURE_FACE)) {
            return 1;
        }
        if (Build.VERSION.SDK_INT >= 29 && packages.hasSystemFeature(PackageManager.FEATURE_IRIS)) {
            return 3;
        }
        return Build.VERSION.SDK_INT >= 29 ? 4 : 0;
    }

    /// 弹出系统的确认，结果经 nativeBiometricDone 交回：0 成功，1 取消，2 没录入，3 锁住了，4 用不了，5 别的失败
    public void aureoleAuthenticate(int id, String reason, boolean allowPasscode, String cancel) {
        if (Build.VERSION.SDK_INT < 28) {
            nativeBiometricDone(id, 4, "系统的生物识别要 Android 9 起");
            return;
        }
        runOnUiThread(() -> {
            BiometricPrompt.Builder builder = new BiometricPrompt.Builder(this).setTitle(reason);
            boolean credential = allowPasscode;
            if (credential && Build.VERSION.SDK_INT >= 30) {
                builder.setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG
                    | BiometricManager.Authenticators.BIOMETRIC_WEAK | BiometricManager.Authenticators.DEVICE_CREDENTIAL);
            } else if (credential) {
                builder.setDeviceCredentialAllowed(true);
            } else {
                builder.setNegativeButton(cancel != null ? cancel : getString(android.R.string.cancel), getMainExecutor(),
                    (dialog, which) -> nativeBiometricDone(id, 1, ""));
            }
            builder.build().authenticate(new CancellationSignal(), getMainExecutor(), new BiometricPrompt.AuthenticationCallback() {
                @Override
                public void onAuthenticationSucceeded(BiometricPrompt.AuthenticationResult result) {
                    nativeBiometricDone(id, 0, "");
                }

                @Override
                public void onAuthenticationError(int code, CharSequence message) {
                    int kind;
                    switch (code) {
                        case BiometricPrompt.BIOMETRIC_ERROR_USER_CANCELED:
                        case BiometricPrompt.BIOMETRIC_ERROR_CANCELED:
                        case BiometricPrompt.BIOMETRIC_ERROR_TIMEOUT:
                            kind = 1;
                            break;
                        case BiometricPrompt.BIOMETRIC_ERROR_NO_BIOMETRICS:
                            kind = 2;
                            break;
                        case BiometricPrompt.BIOMETRIC_ERROR_LOCKOUT:
                        case BiometricPrompt.BIOMETRIC_ERROR_LOCKOUT_PERMANENT:
                            kind = 3;
                            break;
                        case BiometricPrompt.BIOMETRIC_ERROR_HW_NOT_PRESENT:
                        case BiometricPrompt.BIOMETRIC_ERROR_HW_UNAVAILABLE:
                        case BiometricPrompt.BIOMETRIC_ERROR_NO_DEVICE_CREDENTIAL:
                            kind = 4;
                            break;
                        default:
                            kind = 5;
                            break;
                    }
                    nativeBiometricDone(id, kind, message != null ? message.toString() : "");
                }
            });
        });
    }

    // ---- 定位：系统的 LocationManager（不依赖谷歌服务），结果经 nativeLocation 交回：0 位置，1 没允许，2 用不了，3 别的失败 ----

    private static final int LOCATION_PERMISSION_REQUEST = 0x3f01;

    /// 一个位置更新：要不要精确、移动多少米才报；监听挂上以后才有
    static final class LocationWatch {
        final boolean precise;
        final float distance;
        LocationListener listener;

        LocationWatch(boolean precise, float distance) {
            this.precise = precise;
            this.distance = distance;
        }
    }

    /// 只在界面线程上读写
    private final java.util.Map<Integer, LocationWatch> locationWatches = new HashMap<>();

    private static void reportLocation(int id, int code, String message) {
        nativeLocation(id, code, message, Double.NaN, Double.NaN, Double.NaN, Double.NaN, Double.NaN, Double.NaN, Double.NaN, Double.NaN);
    }

    private static void reportLocation(int id, Location location) {
        double altitudeAccuracy = location.hasVerticalAccuracy() ? location.getVerticalAccuracyMeters() : Double.NaN;
        nativeLocation(id, 0, "", location.getLatitude(), location.getLongitude(), location.getAccuracy(),
            location.hasAltitude() ? location.getAltitude() : Double.NaN, altitudeAccuracy,
            location.hasBearing() ? location.getBearing() : Double.NaN, location.hasSpeed() ? location.getSpeed() : Double.NaN,
            (double) location.getTime());
    }

    /// 应用的清单里声明了这个权限（打包设置的 android-permissions）
    private boolean declared(String permission) {
        try {
            String[] requested = getPackageManager().getPackageInfo(getPackageName(), PackageManager.GET_PERMISSIONS).requestedPermissions;
            if (requested != null) {
                for (String name : requested) {
                    if (permission.equals(name)) {
                        return true;
                    }
                }
            }
        } catch (PackageManager.NameNotFoundException ignored) {
        }
        return false;
    }

    private boolean granted(String permission) {
        return checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED;
    }

    public void aureoleLocationStart(int id, boolean precise, float distance) {
        runOnUiThread(() -> {
            String fine = android.Manifest.permission.ACCESS_FINE_LOCATION;
            String coarse = android.Manifest.permission.ACCESS_COARSE_LOCATION;
            if (!declared(precise ? fine : coarse)) {
                reportLocation(id, 2, "清单里没声明定位权限：在打包设置的 android-permissions 里写 " + (precise ? "ACCESS_FINE_LOCATION" : "ACCESS_COARSE_LOCATION"));
                return;
            }
            LocationWatch watch = new LocationWatch(precise, distance);
            locationWatches.put(id, watch);
            if (granted(fine) || granted(coarse)) {
                beginLocation(id, watch);
            } else {
                requestPermissions(precise ? new String[] {fine, coarse} : new String[] {coarse}, LOCATION_PERMISSION_REQUEST);
            }
        });
    }

    /// 用户答完定位权限：给了（精确的或大概的）就开始，没给的报没允许
    private void locationPermissionAnswered() {
        boolean any = granted(android.Manifest.permission.ACCESS_FINE_LOCATION) || granted(android.Manifest.permission.ACCESS_COARSE_LOCATION);
        for (java.util.Map.Entry<Integer, LocationWatch> entry : new java.util.ArrayList<>(locationWatches.entrySet())) {
            if (entry.getValue().listener != null) {
                continue;
            }
            if (any) {
                beginLocation(entry.getKey(), entry.getValue());
            } else {
                locationWatches.remove(entry.getKey());
                reportLocation(entry.getKey(), 1, "");
            }
        }
    }

    /// 在系统的定位来源上挂监听：有融合来源（Android 12 起）用它、按要不要精确定精度档位，不然精确时用卫星、再加网络；
    /// 先交一个两分钟内的上次位置
    private void beginLocation(int id, LocationWatch watch) {
        LocationManager manager = getSystemService(LocationManager.class);
        if (manager == null) {
            locationWatches.remove(id);
            reportLocation(id, 2, "没有定位服务");
            return;
        }
        if (Build.VERSION.SDK_INT >= 28 && !manager.isLocationEnabled()) {
            locationWatches.remove(id);
            reportLocation(id, 1, "系统设置里关了定位");
            return;
        }
        // 用户只给了大概位置时退成大概的
        boolean precise = watch.precise && granted(android.Manifest.permission.ACCESS_FINE_LOCATION);
        java.util.List<String> providers = new java.util.ArrayList<>();
        if (Build.VERSION.SDK_INT >= 31 && manager.hasProvider(LocationManager.FUSED_PROVIDER) && manager.isProviderEnabled(LocationManager.FUSED_PROVIDER)) {
            providers.add(LocationManager.FUSED_PROVIDER);
        } else {
            if (precise && manager.isProviderEnabled(LocationManager.GPS_PROVIDER)) {
                providers.add(LocationManager.GPS_PROVIDER);
            }
            if (manager.isProviderEnabled(LocationManager.NETWORK_PROVIDER)) {
                providers.add(LocationManager.NETWORK_PROVIDER);
            }
        }
        if (providers.isEmpty()) {
            locationWatches.remove(id);
            reportLocation(id, 2, "没有能用的定位来源");
            return;
        }
        // Android 11 以前这几个方法没有默认实现：都写上
        watch.listener = new LocationListener() {
            @Override
            public void onLocationChanged(Location location) {
                reportLocation(id, location);
            }

            @Override
            public void onStatusChanged(String provider, int status, Bundle extras) {
            }

            @Override
            public void onProviderEnabled(String provider) {
            }

            @Override
            public void onProviderDisabled(String provider) {
            }
        };
        Location recent = null;
        try {
            for (String provider : providers) {
                if (Build.VERSION.SDK_INT >= 31) {
                    // 按来源名字登记时系统默认用"均衡耗电"，融合来源就不开卫星：要精确时明说要高精度
                    android.location.LocationRequest request = new android.location.LocationRequest.Builder(1000)
                        .setQuality(precise ? android.location.LocationRequest.QUALITY_HIGH_ACCURACY : android.location.LocationRequest.QUALITY_BALANCED_POWER_ACCURACY)
                        .setMinUpdateDistanceMeters(watch.distance)
                        .build();
                    manager.requestLocationUpdates(provider, request, getMainExecutor(), watch.listener);
                } else {
                    manager.requestLocationUpdates(provider, 1000, watch.distance, watch.listener, getMainLooper());
                }
                Location last = manager.getLastKnownLocation(provider);
                if (last != null && (recent == null || last.getTime() > recent.getTime())) {
                    recent = last;
                }
            }
        } catch (SecurityException error) {
            locationWatches.remove(id);
            reportLocation(id, 1, "");
            return;
        }
        if (recent != null && System.currentTimeMillis() - recent.getTime() < 120_000) {
            reportLocation(id, recent);
        }
    }

    public void aureoleLocationStop(int id) {
        runOnUiThread(() -> {
            LocationWatch watch = locationWatches.remove(id);
            LocationManager manager = getSystemService(LocationManager.class);
            if (watch != null && watch.listener != null && manager != null) {
                manager.removeUpdates(watch.listener);
            }
        });
    }

    // ---- 相机画面（aureole-camera）：Camera2。预览画在 TextureView 上、经覆盖层盖在元素的位置上；认码时另要一路小的灰度帧，
    //      每秒约 8 帧交给 Rust（nativeCameraFrame）认；拍照用一路 JPEG。状态经 nativeCameraStatus：0 开着，1 没允许，2 用不了，3 出错 ----

    static native void nativeCameraStatus(long id, int code, String message);
    static native void nativeCameraFrame(long id, byte[] luma, int width, int height, int rotation, boolean mirrored);
    static native void nativeCameraCaptured(long id, long token, String path, String error);

    private static final int CAMERA_PERMISSION_REQUEST = 0x3f02;

    /// 一个相机画面的状态：界面线程上建、关，相机的回调在它自己的线程上
    static final class CameraSession {
        final long id;
        final boolean front;
        final boolean scanning;
        volatile boolean torch;
        volatile boolean closed;
        TextureView view;
        CameraDevice device;
        CameraCaptureSession session;
        CaptureRequest.Builder request;
        ImageReader frames;
        ImageReader still;
        HandlerThread thread;
        Handler handler;
        Size previewSize;
        int sensorOrientation = 90;
        volatile long pendingCapture = -1;
        long lastFrame;

        CameraSession(long id, boolean front, boolean scanning, boolean torch) {
            this.id = id;
            this.front = front;
            this.scanning = scanning;
            this.torch = torch;
        }
    }

    /// 只在界面线程上读写
    private final HashMap<Long, CameraSession> cameras = new HashMap<>();

    public void aureoleCameraStart(long id, boolean front, boolean scanning, boolean torch) {
        runOnUiThread(() -> {
            if (!declared(android.Manifest.permission.CAMERA)) {
                nativeCameraStatus(id, 2, "清单里没声明相机权限：在打包设置的 android-permissions 里写 CAMERA");
                return;
            }
            CameraSession session = new CameraSession(id, front, scanning, torch);
            session.view = new TextureView(this);
            session.view.setSurfaceTextureListener(new TextureView.SurfaceTextureListener() {
                @Override
                public void onSurfaceTextureAvailable(SurfaceTexture texture, int width, int height) {
                    openCamera(session);
                }

                @Override
                public void onSurfaceTextureSizeChanged(SurfaceTexture texture, int width, int height) {
                    fitPreview(session);
                }

                @Override
                public boolean onSurfaceTextureDestroyed(SurfaceTexture texture) {
                    return true;
                }

                @Override
                public void onSurfaceTextureUpdated(SurfaceTexture texture) {
                }
            });
            cameras.put(id, session);
            attachOverlay(id, session.view);
            if (!granted(android.Manifest.permission.CAMERA)) {
                requestPermissions(new String[] {android.Manifest.permission.CAMERA}, CAMERA_PERMISSION_REQUEST);
            }
        });
    }

    private void cameraPermissionAnswered() {
        boolean allowed = granted(android.Manifest.permission.CAMERA);
        for (CameraSession session : new ArrayList<>(cameras.values())) {
            if (session.thread != null) {
                continue;
            }
            if (allowed) {
                openCamera(session);
            } else {
                nativeCameraStatus(session.id, 1, "");
            }
        }
    }

    /// 不超过 limit 个像素的尺寸里最大的
    private static Size pickSize(Size[] sizes, long limit) {
        Size best = null;
        for (Size size : sizes) {
            long pixels = (long) size.getWidth() * size.getHeight();
            if (pixels <= limit && (best == null || pixels > (long) best.getWidth() * best.getHeight())) {
                best = size;
            }
        }
        return best != null ? best : sizes[sizes.length - 1];
    }

    /// 有权限、画面准备好了才开（两样哪样后到都从这里开）
    private void openCamera(CameraSession s) {
        if (s.closed || s.thread != null || !granted(android.Manifest.permission.CAMERA) || !s.view.isAvailable()) {
            return;
        }
        CameraManager manager = getSystemService(CameraManager.class);
        try {
            String chosen = null;
            int wanted = s.front ? CameraCharacteristics.LENS_FACING_FRONT : CameraCharacteristics.LENS_FACING_BACK;
            for (String cameraId : manager.getCameraIdList()) {
                Integer facing = manager.getCameraCharacteristics(cameraId).get(CameraCharacteristics.LENS_FACING);
                if (facing != null && facing == wanted) {
                    chosen = cameraId;
                    break;
                }
            }
            if (chosen == null) {
                nativeCameraStatus(s.id, 2, s.front ? "这台设备没有前面的相机" : "这台设备没有后面的相机");
                return;
            }
            CameraCharacteristics info = manager.getCameraCharacteristics(chosen);
            Integer orientation = info.get(CameraCharacteristics.SENSOR_ORIENTATION);
            s.sensorOrientation = orientation != null ? orientation : 90;
            StreamConfigurationMap map = info.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
            s.previewSize = pickSize(map.getOutputSizes(SurfaceTexture.class), 1920L * 1080);
            Size still = pickSize(map.getOutputSizes(ImageFormat.JPEG), Long.MAX_VALUE);
            s.thread = new HandlerThread("aureole-camera");
            s.thread.start();
            s.handler = new Handler(s.thread.getLooper());
            s.still = ImageReader.newInstance(still.getWidth(), still.getHeight(), ImageFormat.JPEG, 2);
            s.still.setOnImageAvailableListener(reader -> saveStill(s, reader), s.handler);
            if (s.scanning) {
                Size frame = pickSize(map.getOutputSizes(ImageFormat.YUV_420_888), 640L * 480);
                s.frames = ImageReader.newInstance(frame.getWidth(), frame.getHeight(), ImageFormat.YUV_420_888, 2);
                s.frames.setOnImageAvailableListener(reader -> sendFrame(s, reader), s.handler);
            }
            manager.openCamera(chosen, new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice device) {
                    if (s.closed) {
                        device.close();
                        return;
                    }
                    s.device = device;
                    startPreview(s);
                }

                @Override
                public void onDisconnected(CameraDevice device) {
                    device.close();
                    s.device = null;
                }

                @Override
                public void onError(CameraDevice device, int error) {
                    device.close();
                    s.device = null;
                    nativeCameraStatus(s.id, 3, "相机出错（" + error + "），可能被别的应用占着");
                }
            }, s.handler);
        } catch (CameraAccessException | SecurityException | IllegalArgumentException e) {
            nativeCameraStatus(s.id, 3, String.valueOf(e.getMessage()));
        }
    }

    private void startPreview(CameraSession s) {
        try {
            SurfaceTexture texture = s.view.getSurfaceTexture();
            if (texture == null) {
                return;
            }
            texture.setDefaultBufferSize(s.previewSize.getWidth(), s.previewSize.getHeight());
            Surface preview = new Surface(texture);
            List<Surface> outputs = new ArrayList<>();
            outputs.add(preview);
            outputs.add(s.still.getSurface());
            s.request = s.device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            s.request.addTarget(preview);
            if (s.frames != null) {
                outputs.add(s.frames.getSurface());
                s.request.addTarget(s.frames.getSurface());
            }
            s.request.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
            s.device.createCaptureSession(outputs, new CameraCaptureSession.StateCallback() {
                @Override
                public void onConfigured(CameraCaptureSession session) {
                    if (s.closed) {
                        session.close();
                        return;
                    }
                    s.session = session;
                    repeat(s);
                    nativeCameraStatus(s.id, 0, "");
                    runOnUiThread(() -> fitPreview(s));
                }

                @Override
                public void onConfigureFailed(CameraCaptureSession session) {
                    nativeCameraStatus(s.id, 3, "相机的输出配不起来");
                }
            }, s.handler);
        } catch (CameraAccessException | IllegalStateException e) {
            nativeCameraStatus(s.id, 3, String.valueOf(e.getMessage()));
        }
    }

    /// 按此刻的设置（手电筒）一直出预览
    private static void repeat(CameraSession s) {
        if (s.session == null || s.request == null) {
            return;
        }
        s.request.set(CaptureRequest.FLASH_MODE, s.torch ? CaptureRequest.FLASH_MODE_TORCH : CaptureRequest.FLASH_MODE_OFF);
        try {
            s.session.setRepeatingRequest(s.request.build(), null, s.handler);
        } catch (CameraAccessException | IllegalStateException ignored) {
        }
    }

    /// 画面要转多少度才是正的（传感器的方向和界面的方向合起来）
    private int uprightRotation(CameraSession s) {
        int degrees = display().getRotation() * 90;
        return s.front ? (s.sensorOrientation + degrees) % 360 : (s.sensorOrientation - degrees + 360) % 360;
    }

    /// 预览铺满视图（多出来的裁掉）、跟着界面转。画面按传感器的方向出来，竖屏时 SurfaceTexture 自己转正、只拉伸，
    /// 这里按比例放大；横屏时按相机示例的办法再转一次
    private void fitPreview(CameraSession s) {
        int width = s.view.getWidth();
        int height = s.view.getHeight();
        if (width == 0 || height == 0 || s.previewSize == null) {
            return;
        }
        int rotation = display().getRotation();
        Matrix matrix = new Matrix();
        RectF view = new RectF(0, 0, width, height);
        float cx = view.centerX();
        float cy = view.centerY();
        if (rotation == Surface.ROTATION_90 || rotation == Surface.ROTATION_270) {
            RectF buffer = new RectF(0, 0, s.previewSize.getHeight(), s.previewSize.getWidth());
            buffer.offset(cx - buffer.centerX(), cy - buffer.centerY());
            matrix.setRectToRect(view, buffer, Matrix.ScaleToFit.FILL);
            float scale = Math.max((float) height / s.previewSize.getHeight(), (float) width / s.previewSize.getWidth());
            matrix.postScale(scale, scale, cx, cy);
            matrix.postRotate(90 * (rotation - 2), cx, cy);
        } else {
            boolean sideways = s.sensorOrientation % 180 != 0;
            float content = sideways ? (float) s.previewSize.getHeight() / s.previewSize.getWidth() : (float) s.previewSize.getWidth() / s.previewSize.getHeight();
            float aspect = (float) width / height;
            if (aspect > content) {
                matrix.setScale(1f, aspect / content, cx, cy);
            } else {
                matrix.setScale(content / aspect, 1f, cx, cy);
            }
            if (rotation == Surface.ROTATION_180) {
                matrix.postRotate(180, cx, cy);
            }
        }
        s.view.setTransform(matrix);
    }

    /// 把一帧的亮度（灰度）交给 Rust 认码，每秒最多约 8 帧
    private void sendFrame(CameraSession s, ImageReader reader) {
        Image image = reader.acquireLatestImage();
        if (image == null) {
            return;
        }
        try {
            long now = SystemClock.uptimeMillis();
            if (s.closed || now - s.lastFrame < 120) {
                return;
            }
            s.lastFrame = now;
            Image.Plane plane = image.getPlanes()[0];
            ByteBuffer buffer = plane.getBuffer();
            int width = image.getWidth();
            int height = image.getHeight();
            int stride = plane.getRowStride();
            byte[] luma = new byte[width * height];
            for (int row = 0; row < height; row++) {
                buffer.position(row * stride);
                buffer.get(luma, row * width, width);
            }
            nativeCameraFrame(s.id, luma, width, height, uprightRotation(s), s.front);
        } finally {
            image.close();
        }
    }

    private void saveStill(CameraSession s, ImageReader reader) {
        Image image = reader.acquireNextImage();
        if (image == null) {
            return;
        }
        long token = s.pendingCapture;
        s.pendingCapture = -1;
        try {
            ByteBuffer buffer = image.getPlanes()[0].getBuffer();
            byte[] jpeg = new byte[buffer.remaining()];
            buffer.get(jpeg);
            File folder = new File(getCacheDir(), "aureole-camera");
            folder.mkdirs();
            File file = new File(folder, "photo-" + s.id + "-" + token + ".jpg");
            try (FileOutputStream out = new FileOutputStream(file)) {
                out.write(jpeg);
            }
            nativeCameraCaptured(s.id, token, file.getAbsolutePath(), null);
        } catch (IOException e) {
            nativeCameraCaptured(s.id, token, null, "存不了照片：" + e.getMessage());
        } finally {
            image.close();
        }
    }

    public void aureoleCameraCapture(long id, long token) {
        runOnUiThread(() -> {
            CameraSession s = cameras.get(id);
            if (s == null || s.session == null || s.pendingCapture != -1) {
                nativeCameraCaptured(id, token, null, s == null || s.session == null ? "相机没开着" : "上一张还没拍完");
                return;
            }
            try {
                s.pendingCapture = token;
                CaptureRequest.Builder request = s.device.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE);
                request.addTarget(s.still.getSurface());
                request.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
                request.set(CaptureRequest.JPEG_ORIENTATION, uprightRotation(s));
                request.set(CaptureRequest.FLASH_MODE, s.torch ? CaptureRequest.FLASH_MODE_TORCH : CaptureRequest.FLASH_MODE_OFF);
                s.session.capture(request.build(), null, s.handler);
            } catch (CameraAccessException | IllegalStateException e) {
                s.pendingCapture = -1;
                nativeCameraCaptured(id, token, null, String.valueOf(e.getMessage()));
            }
        });
    }

    public void aureoleCameraTorch(long id, boolean on) {
        runOnUiThread(() -> {
            CameraSession s = cameras.get(id);
            if (s != null) {
                s.torch = on;
                repeat(s);
            }
        });
    }

    public void aureoleCameraStop(long id) {
        runOnUiThread(() -> {
            CameraSession s = cameras.remove(id);
            if (s == null) {
                return;
            }
            s.closed = true;
            if (s.session != null) {
                s.session.close();
            }
            if (s.device != null) {
                s.device.close();
            }
            if (s.frames != null) {
                s.frames.close();
            }
            if (s.still != null) {
                s.still.close();
            }
            if (s.thread != null) {
                s.thread.quitSafely();
            }
            detachOverlay(id);
        });
    }

    public void aureoleHaptic(int kind) {
        runOnUiThread(() -> {
            int constant;
            switch (kind) {
                case 0: constant = HapticFeedbackConstants.CLOCK_TICK; break;
                case 1: constant = HapticFeedbackConstants.VIRTUAL_KEY; break;
                case 2: constant = HapticFeedbackConstants.LONG_PRESS; break;
                case 3: constant = Build.VERSION.SDK_INT >= 27 ? HapticFeedbackConstants.TEXT_HANDLE_MOVE : HapticFeedbackConstants.CLOCK_TICK; break;
                case 4: constant = Build.VERSION.SDK_INT >= 30 ? HapticFeedbackConstants.CONFIRM : HapticFeedbackConstants.VIRTUAL_KEY; break;
                default: constant = Build.VERSION.SDK_INT >= 30 ? HapticFeedbackConstants.REJECT : HapticFeedbackConstants.LONG_PRESS; break;
            }
            view.performHapticFeedback(constant);
        });
    }

    public String aureoleLanguage() {
        return Locale.getDefault().toLanguageTag();
    }

    public String aureoleAppName() {
        return getApplicationInfo().loadLabel(getPackageManager()).toString();
    }

    public boolean aureoleLowPower() {
        PowerManager power = (PowerManager) getSystemService(Context.POWER_SERVICE);
        return power != null && power.isPowerSaveMode();
    }

    public void aureoleAlert(String title, String message) {
        runOnUiThread(() -> new AlertDialog.Builder(this).setTitle(title).setMessage(message).setPositiveButton(android.R.string.ok, null).show());
    }

    /// 框架的帧时钟要不要显示同步的帧回调（只在界面线程上读写）
    private static boolean vsyncWanted;
    private static boolean vsyncPosted;
    /// Android 13 以前：只有这一帧的时刻
    private static final Choreographer.FrameCallback VSYNC = new Choreographer.FrameCallback() {
        @Override
        public void doFrame(long frameTimeNanos) {
            vsyncPosted = false;
            if (vsyncWanted) {
                nativeVsync(frameTimeNanos, 0);
                vsyncPosted = true;
                Choreographer.getInstance().postFrameCallback(this);
            }
        }
    };
    /// Android 13 起：还有系统推荐的时间线上这一帧预计上屏的时刻（动画按它推进）
    private static Object vsyncData;

    private static void postVsync() {
        if (Build.VERSION.SDK_INT >= 33) {
            if (vsyncData == null) {
                vsyncData = (Choreographer.VsyncCallback) data -> {
                    vsyncPosted = false;
                    if (vsyncWanted) {
                        nativeVsync(data.getFrameTimeNanos(), data.getPreferredFrameTimeline().getExpectedPresentationTimeNanos());
                        vsyncPosted = true;
                        postVsync();
                    }
                };
            }
            Choreographer.getInstance().postVsyncCallback((Choreographer.VsyncCallback) vsyncData);
        } else {
            Choreographer.getInstance().postFrameCallback(VSYNC);
        }
    }

    /// 开始、停止显示同步的帧回调：开着时每次刷新交给框架，停了就不再要（没事做时不唤醒）
    public void aureoleVsync(boolean active) {
        runOnUiThread(() -> {
            vsyncWanted = active;
            if (active && !vsyncPosted) {
                vsyncPosted = true;
                postVsync();
            }
        });
    }

    // ---- 页面视图（aureole-webview 在手机上用系统的 WebView，盖在元素的位置上） ----

    // ---- 原生覆盖层：盖在框架画面上面、放在元素位置上的系统视图（页面视图、相机画面），外面一层裁剪容器 ----

    /// 编号由 Rust 那边统一发（aureole_platform::overlay::next_id），各功能不会撞号；只在界面线程上读写
    private final HashMap<Long, FrameLayout> overlays = new HashMap<>();

    /// 把 content 放进新的裁剪容器、加到布局最上面，先藏着（界面线程上调用）
    void attachOverlay(long id, View content) {
        FrameLayout clip = new FrameLayout(this);
        clip.setClipChildren(true);
        clip.setVisibility(View.GONE);
        clip.addView(content, new FrameLayout.LayoutParams(0, 0));
        root.addView(clip, new FrameLayout.LayoutParams(0, 0));
        overlays.put(id, clip);
    }

    /// 拿下覆盖层（界面线程上调用）
    void detachOverlay(long id) {
        FrameLayout clip = overlays.remove(id);
        if (clip != null) {
            clip.removeAllViews();
            root.removeView(clip);
        }
    }

    /// 放到元素的位置（逻辑像素）：x、y、width、height 是整个元素，v 开头的是看得见的部分；不可见时藏起来
    public void aureoleOverlayPlace(long id, float x, float y, float width, float height, float vx, float vy, float vwidth, float vheight, boolean visible) {
        float k = density();
        runOnUiThread(() -> {
            FrameLayout clip = overlays.get(id);
            if (clip == null || clip.getChildCount() == 0) {
                return;
            }
            if (!visible) {
                clip.setVisibility(View.GONE);
                return;
            }
            FrameLayout.LayoutParams outer = new FrameLayout.LayoutParams(Math.round(vwidth * k), Math.round(vheight * k));
            outer.leftMargin = Math.round(vx * k);
            outer.topMargin = Math.round(vy * k);
            clip.setLayoutParams(outer);
            FrameLayout.LayoutParams inner = new FrameLayout.LayoutParams(Math.round(width * k), Math.round(height * k));
            inner.leftMargin = Math.round((x - vx) * k);
            inner.topMargin = Math.round((y - vy) * k);
            clip.getChildAt(0).setLayoutParams(inner);
            clip.setVisibility(View.VISIBLE);
        });
    }

    /// 页面组件交来的事：0 加载（`text` 是 "1" 开始、"0" 结束），1 地址和能不能后退前进，2 页面的脚本发来的
    static native void nativeWebEvent(long id, int kind, String text, boolean back, boolean forward);
    /// 自定义协议的请求交给应用：答复是 {状态码, 类型, 响应头（名字、值交替）, 内容}；不是登记了的协议时是 null
    static native Object[] nativeWebServe(String url, String method, String[] headers);

    private final HashMap<Long, WebView> webViews = new HashMap<>();

    /// 建页面组件：底色（ARGB）、页面一开始就有的脚本，放进布局（先藏着），打开 `url`
    @android.annotation.SuppressLint("SetJavaScriptEnabled")
    public void aureoleWebCreate(long id, int background, String url, String script) {
        runOnUiThread(() -> {
            WebView web = new WebView(this);
            web.getSettings().setJavaScriptEnabled(true);
            web.getSettings().setDomStorageEnabled(true);
            web.setBackgroundColor(background);
            web.addJavascriptInterface(new WebBridge(id), "AureoleBridge");
            web.setWebViewClient(new WebClient(id, script));
            web.setWebChromeClient(new WebChrome());
            attachOverlay(id, web);
            webViews.put(id, web);
            web.loadUrl(url);
        });
    }

    public void aureoleWebLoad(long id, String url) {
        runOnUiThread(() -> {
            WebView web = webViews.get(id);
            if (web != null) {
                web.loadUrl(url);
            }
        });
    }

    /// 0 重新加载，1 停止，2 后退，3 前进
    public void aureoleWebNavigate(long id, int how) {
        runOnUiThread(() -> {
            WebView web = webViews.get(id);
            if (web == null) {
                return;
            }
            switch (how) {
                case 0: web.reload(); break;
                case 1: web.stopLoading(); break;
                case 2: web.goBack(); break;
                default: web.goForward(); break;
            }
        });
    }

    public void aureoleWebEvaluate(long id, String script) {
        runOnUiThread(() -> {
            WebView web = webViews.get(id);
            if (web != null) {
                web.evaluateJavascript(script, null);
            }
        });
    }

    /// 放到元素的位置上（逻辑像素）：容器在看得见的部分，页面组件按整个元素的位置放在容器里
    public void aureoleWebDestroy(long id) {
        runOnUiThread(() -> {
            detachOverlay(id);
            WebView web = webViews.remove(id);
            if (web != null) {
                web.destroy();
            }
        });
    }

    /// 页面里的 `AureoleBridge.postMessage(文字)`（`window.aureole` 经它发消息）
    static final class WebBridge {
        private final long id;

        WebBridge(long id) {
            this.id = id;
        }

        @JavascriptInterface
        public void postMessage(String text) {
            nativeWebEvent(id, 2, text, false, false);
        }
    }

    /// 页面控制台的输出转到系统日志（标签 `AureoleWeb`），排查页面里的脚本错误用
    static final class WebChrome extends WebChromeClient {
        @Override
        public boolean onConsoleMessage(ConsoleMessage message) {
            String line = message.message() + "（" + message.sourceId() + ":" + message.lineNumber() + "）";
            switch (message.messageLevel()) {
                case ERROR: Log.e("AureoleWeb", line); break;
                case WARNING: Log.w("AureoleWeb", line); break;
                default: Log.i("AureoleWeb", line); break;
            }
            return true;
        }
    }

    /// 加载状态、地址、自定义协议的请求；开始加载时注入 `window.aureole`（Android 没有在文档开始时注入的接口，
    /// 自定义协议的页面由框架在答复里带上）
    static final class WebClient extends WebViewClient {
        private final long id;
        private final String script;

        WebClient(long id, String script) {
            this.id = id;
            this.script = script;
        }

        @Override
        public void onPageStarted(WebView view, String url, Bitmap favicon) {
            nativeWebEvent(id, 0, "1", false, false);
            view.evaluateJavascript(script, null);
        }

        @Override
        public void onPageFinished(WebView view, String url) {
            view.evaluateJavascript(script, null);
            nativeWebEvent(id, 0, "0", false, false);
            nativeWebEvent(id, 1, url, view.canGoBack(), view.canGoForward());
        }

        @Override
        public void doUpdateVisitedHistory(WebView view, String url, boolean reload) {
            nativeWebEvent(id, 1, url, view.canGoBack(), view.canGoForward());
        }

        @Override
        public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
            String scheme = request.getUrl().getScheme();
            if (scheme == null || scheme.equals("http") || scheme.equals("https") || scheme.equals("data") || scheme.equals("blob") || scheme.equals("about") || scheme.equals("file")) {
                return null;
            }
            List<String> headers = new ArrayList<>();
            for (java.util.Map.Entry<String, String> header : request.getRequestHeaders().entrySet()) {
                headers.add(header.getKey());
                headers.add(header.getValue());
            }
            Object[] answer = nativeWebServe(request.getUrl().toString(), request.getMethod(), headers.toArray(new String[0]));
            if (answer == null) {
                return null;
            }
            String[] pairs = (String[]) answer[2];
            java.util.Map<String, String> responseHeaders = new HashMap<>();
            for (int i = 0; i + 1 < pairs.length; i += 2) {
                responseHeaders.put(pairs[i], pairs[i + 1]);
            }
            String type = (String) answer[1];
            String charset = null;
            int semicolon = type.indexOf(';');
            if (semicolon >= 0) {
                String rest = type.substring(semicolon + 1).trim();
                if (rest.toLowerCase(Locale.ROOT).startsWith("charset=")) {
                    charset = rest.substring(8);
                }
                type = type.substring(0, semicolon).trim();
            } else if (type.startsWith("text/") || type.contains("javascript") || type.contains("json")) {
                charset = "UTF-8";
            }
            int status = (Integer) answer[0];
            return new WebResourceResponse(type, charset, status, status < 400 ? "OK" : "Error", responseHeaders, new ByteArrayInputStream((byte[]) answer[3]));
        }
    }

    /// 画画面的视图（读屏的适配器装在它上面）
    public View aureoleView() {
        return view;
    }

    public void aureoleFinish() {
        runOnUiThread(this::finishAndRemoveTask);
    }

    public void aureoleMoveToBack() {
        runOnUiThread(() -> moveTaskToBack(true));
    }

    /// 深色外观时状态栏、导航栏的图标用浅色，浅色外观时用深色
    @SuppressWarnings("deprecation")
    public void aureoleSetDarkBars(boolean dark) {
        runOnUiThread(() -> {
            if (Build.VERSION.SDK_INT >= 30) {
                WindowInsetsController controller = getWindow().getInsetsController();
                if (controller != null) {
                    int light = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                    controller.setSystemBarsAppearance(dark ? 0 : light, light);
                }
            } else {
                View decor = getWindow().getDecorView();
                int flags = decor.getSystemUiVisibility();
                int light = View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR;
                decor.setSystemUiVisibility(dark ? flags & ~light : flags | light);
            }
        });
    }

    public void aureoleShowKeyboard(int inputType, int imeOptions) {
        runOnUiThread(() -> {
            if (!isCurrent(this)) return;
            view.connection = null;
            view.textActive = true;
            view.inputType = inputType;
            view.imeOptions = imeOptions;
            view.requestFocus();
            imm.restartInput(view);
            if (Build.VERSION.SDK_INT >= 30 && getWindow().getInsetsController() != null) {
                getWindow().getInsetsController().show(WindowInsets.Type.ime());
            } else {
                imm.showSoftInput(view, 0);
            }
        });
    }

    public void aureoleHideKeyboard() {
        runOnUiThread(() -> {
            if (!isCurrent(this)) return;
            view.connection = null;
            view.textActive = false;
            imm.hideSoftInputFromWindow(view.getWindowToken(), 0);
            imm.restartInput(view);
        });
    }

    public void aureoleRestartInput() {
        runOnUiThread(() -> {
            if (!isCurrent(this)) return;
            view.connection = null;
            imm.restartInput(view);
        });
    }

    public void aureoleUpdateSelection(int start, int end, int composingStart, int composingEnd) {
        runOnUiThread(() -> imm.updateSelection(view, start, end, composingStart, composingEnd));
    }

    // ---- 选文件、存文件（系统的存储访问框架） ----

    /// 进行中的选择：请求码 -> 种类（0 选文件，2 存文件）。请求码是框架的编号加上它
    private static final int FILE_REQUEST = 0x4000;
    private static final HashMap<Integer, Integer> FILE_KINDS = new HashMap<>();
    /// 存文件时盯着的临时文件：写完关上时拷到用户选的位置（进程在就一直盯着，应用可以再写）
    private static final List<FileObserver> SAVE_WATCHERS = new ArrayList<>();

    /// 弹出系统的文件选择。`kind`：0 选文件，2 存文件；`extensions` 不带点，空的表示不限
    public void aureoleFileDialog(int id, int kind, boolean multiple, String[] extensions, String fileName) {
        runOnUiThread(() -> {
            Intent intent = new Intent(kind == 2 ? Intent.ACTION_CREATE_DOCUMENT : Intent.ACTION_OPEN_DOCUMENT);
            intent.addCategory(Intent.CATEGORY_OPENABLE);
            List<String> types = new ArrayList<>();
            MimeTypeMap mimes = MimeTypeMap.getSingleton();
            for (String extension : extensions) {
                String type = mimes.getMimeTypeFromExtension(extension.toLowerCase(Locale.ROOT));
                if (type != null && !types.contains(type)) {
                    types.add(type);
                }
            }
            if (types.size() == 1) {
                intent.setType(types.get(0));
            } else {
                intent.setType(kind == 2 ? "application/octet-stream" : "*/*");
                if (types.size() > 1 && kind != 2) {
                    intent.putExtra(Intent.EXTRA_MIME_TYPES, types.toArray(new String[0]));
                }
            }
            if (kind == 0 && multiple) {
                intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
            }
            if (kind == 2 && fileName != null) {
                intent.putExtra(Intent.EXTRA_TITLE, fileName);
            }
            FILE_KINDS.put(FILE_REQUEST + id, kind);
            try {
                startActivityForResult(intent, FILE_REQUEST + id);
            } catch (ActivityNotFoundException e) {
                FILE_KINDS.remove(FILE_REQUEST + id);
                Log.w("aureole", "没有能选文件的应用", e);
                nativeFileDialogDone(id, new String[0]);
            }
        });
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        Integer kind = FILE_KINDS.remove(requestCode);
        if (kind == null) {
            return;
        }
        int id = requestCode - FILE_REQUEST;
        List<Uri> uris = new ArrayList<>();
        if (resultCode == RESULT_OK && data != null) {
            ClipData clip = data.getClipData();
            if (clip != null) {
                for (int i = 0; i < clip.getItemCount(); i++) {
                    uris.add(clip.getItemAt(i).getUri());
                }
            } else if (data.getData() != null) {
                uris.add(data.getData());
            }
        }
        Context app = getApplicationContext();
        if (kind == 4) {
            String path = CAMERA_FILES.remove(id);
            File file = path != null ? new File(path) : null;
            boolean taken = resultCode == RESULT_OK && file != null && file.length() > 0;
            if (!taken && file != null) {
                file.delete();
            }
            nativeFileDialogDone(id, taken ? new String[] {path} : new String[0]);
            return;
        }
        int limit = kind == 3 ? PHOTO_LIMITS.getOrDefault(id, Integer.MAX_VALUE) : Integer.MAX_VALUE;
        PHOTO_LIMITS.remove(id);
        List<Uri> picked = uris.size() > limit ? uris.subList(0, limit) : uris;
        // 拷文件可能要一会儿：不在界面线程上
        new Thread(() -> nativeFileDialogDone(id, kind == 2 ? saveTargets(app, id, picked) : copyUris(app, "aureole-picked/" + id, picked)), "aureole-files").start();
    }

    // ---- 相册、相机、分享 ----

    /// 选照片时最多几张（系统的选择有时不管上限）
    private static final HashMap<Integer, Integer> PHOTO_LIMITS = new HashMap<>();
    /// 拍照时相机写进去的文件
    private static final HashMap<Integer, String> CAMERA_FILES = new HashMap<>();

    /// 系统的照片选择（Android 13 起；更早的系统是选文件里的图片），不用读相册的权限。选好的拷进缓存目录再交出路径
    public void aureolePickPhotos(int id, int limit, boolean videos) {
        runOnUiThread(() -> {
            Intent intent;
            if (Build.VERSION.SDK_INT >= 33) {
                intent = new Intent(MediaStore.ACTION_PICK_IMAGES);
                if (limit > 1) {
                    intent.putExtra(MediaStore.EXTRA_PICK_IMAGES_MAX, Math.min(limit, MediaStore.getPickImagesMaxLimit()));
                }
                if (!videos) {
                    intent.setType("image/*");
                }
            } else {
                intent = new Intent(Intent.ACTION_GET_CONTENT).addCategory(Intent.CATEGORY_OPENABLE);
                if (videos) {
                    intent.setType("*/*").putExtra(Intent.EXTRA_MIME_TYPES, new String[] {"image/*", "video/*"});
                } else {
                    intent.setType("image/*");
                }
                if (limit > 1) {
                    intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
                }
            }
            FILE_KINDS.put(FILE_REQUEST + id, 3);
            PHOTO_LIMITS.put(id, Math.max(limit, 1));
            try {
                startActivityForResult(intent, FILE_REQUEST + id);
            } catch (ActivityNotFoundException e) {
                FILE_KINDS.remove(FILE_REQUEST + id);
                PHOTO_LIMITS.remove(id);
                Log.w("aureole", "没有能选照片的应用", e);
                nativeFileDialogDone(id, new String[0]);
            }
        });
    }

    /// 系统的相机拍一张：照片写进缓存目录（经内容地址交给相机，不用相机的权限）
    public void aureoleTakePhoto(int id) {
        runOnUiThread(() -> {
            File dir = new File(getCacheDir(), "aureole-camera");
            File file = new File(dir, "photo-" + System.currentTimeMillis() + ".jpg");
            Uri uri = dir.isDirectory() || dir.mkdirs() ? Files.uriFor(this, file.getPath()) : null;
            if (uri == null) {
                nativeFileDialogDone(id, new String[0]);
                return;
            }
            Intent intent = new Intent(MediaStore.ACTION_IMAGE_CAPTURE)
                    .putExtra(MediaStore.EXTRA_OUTPUT, uri)
                    .addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION | Intent.FLAG_GRANT_READ_URI_PERMISSION);
            intent.setClipData(ClipData.newRawUri("", uri));
            FILE_KINDS.put(FILE_REQUEST + id, 4);
            CAMERA_FILES.put(id, file.getPath());
            try {
                startActivityForResult(intent, FILE_REQUEST + id);
            } catch (ActivityNotFoundException e) {
                FILE_KINDS.remove(FILE_REQUEST + id);
                CAMERA_FILES.remove(id);
                Log.w("aureole", "没有相机应用", e);
                nativeFileDialogDone(id, new String[0]);
            }
        });
    }

    /// 系统的分享选择：文字、文件（经内容地址，别的应用只拿到读的权限）
    public boolean aureoleShare(String text, String[] paths, String title) {
        ArrayList<Uri> uris = new ArrayList<>();
        String type = null;
        for (String path : paths) {
            Uri uri = Files.uriFor(this, path);
            if (uri == null) {
                continue;
            }
            uris.add(uri);
            String mime = getContentResolver().getType(uri);
            type = type == null || type.equals(mime) ? mime : mimeFamily(type, mime);
        }
        if (uris.isEmpty() && text == null) {
            return false;
        }
        Intent intent;
        if (uris.isEmpty()) {
            intent = new Intent(Intent.ACTION_SEND).setType("text/plain");
        } else if (uris.size() == 1) {
            intent = new Intent(Intent.ACTION_SEND).setType(type).putExtra(Intent.EXTRA_STREAM, uris.get(0));
        } else {
            intent = new Intent(Intent.ACTION_SEND_MULTIPLE).setType(type).putParcelableArrayListExtra(Intent.EXTRA_STREAM, uris);
        }
        if (text != null) {
            intent.putExtra(Intent.EXTRA_TEXT, text);
        }
        if (!uris.isEmpty()) {
            ClipData clip = ClipData.newRawUri("", uris.get(0));
            for (int i = 1; i < uris.size(); i++) {
                clip.addItem(new ClipData.Item(uris.get(i)));
            }
            intent.setClipData(clip);
            intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        }
        Intent chooser = Intent.createChooser(intent, title);
        runOnUiThread(() -> {
            try {
                startActivity(chooser);
            } catch (ActivityNotFoundException e) {
                Log.w("aureole", "没有能分享的应用", e);
            }
        });
        return true;
    }

    /// 两种 MIME 类型的公共部分：`image/png` 和 `image/jpeg` 是 `image/*`，不同大类是 `*/*`
    private static String mimeFamily(String a, String b) {
        if (b == null) {
            return "*/*";
        }
        String left = a.split("/")[0];
        return left.equals(b.split("/")[0]) ? left + "/*" : "*/*";
    }

    /// 内容地址的文件拷进缓存目录（`<folder>/<第几个>/<文件名>`），交出这些路径：应用照普通文件读（选的文件、分享过来的文件）
    private static String[] copyUris(Context context, String folder, List<Uri> uris) {
        List<String> paths = new ArrayList<>();
        for (int i = 0; i < uris.size(); i++) {
            Uri uri = uris.get(i);
            File dir = new File(context.getCacheDir(), folder + "/" + i);
            File file = new File(dir, displayName(context, uri, "file"));
            try (InputStream in = context.getContentResolver().openInputStream(uri)) {
                if (in == null || (!dir.isDirectory() && !dir.mkdirs())) {
                    throw new IOException("打不开 " + uri);
                }
                try (OutputStream out = new FileOutputStream(file)) {
                    copy(in, out);
                }
                paths.add(file.getPath());
            } catch (IOException | SecurityException e) {
                Log.w("aureole", "拷不了文件 " + uri, e);
            }
        }
        return paths.toArray(new String[0]);
    }

    /// 存文件：交出缓存目录里的一个空文件，应用写完关上时把它拷到用户选的位置
    @SuppressWarnings("deprecation")
    private static String[] saveTargets(Context context, int id, List<Uri> uris) {
        if (uris.isEmpty()) {
            return new String[0];
        }
        Uri uri = uris.get(0);
        File dir = new File(context.getCacheDir(), "aureole-saved/" + id);
        File file = new File(dir, displayName(context, uri, "file"));
        try {
            if (!dir.isDirectory() && !dir.mkdirs()) {
                throw new IOException("建不了 " + dir);
            }
            new FileOutputStream(file).close();
        } catch (IOException e) {
            Log.w("aureole", "建不了要存的文件", e);
            return new String[0];
        }
        FileObserver watcher = new FileObserver(file.getPath(), FileObserver.CLOSE_WRITE) {
            @Override
            public void onEvent(int event, String path) {
                try (InputStream in = new FileInputStream(file); OutputStream out = context.getContentResolver().openOutputStream(uri, "wt")) {
                    if (out == null) {
                        throw new IOException("打不开 " + uri);
                    }
                    copy(in, out);
                } catch (IOException | SecurityException e) {
                    Log.w("aureole", "存不到选的位置", e);
                }
            }
        };
        watcher.startWatching();
        synchronized (SAVE_WATCHERS) {
            SAVE_WATCHERS.add(watcher);
        }
        return new String[] {file.getPath()};
    }

    /// 内容地址给人看的文件名（去掉路径分隔符）；拿不到时用 `fallback`
    private static String displayName(Context context, Uri uri, String fallback) {
        String name = null;
        try (Cursor cursor = context.getContentResolver().query(uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) {
                name = cursor.getString(0);
            }
        } catch (RuntimeException e) {
            // 有的提供方不给名字
        }
        if (name == null || name.isEmpty()) {
            name = uri.getLastPathSegment() != null ? uri.getLastPathSegment() : fallback;
        }
        return name.replace('/', '_');
    }

    private static void copy(InputStream in, OutputStream out) throws IOException {
        byte[] buffer = new byte[64 * 1024];
        for (int n; (n = in.read(buffer)) > 0; ) {
            out.write(buffer, 0, n);
        }
    }

    // ---- 系统通知 ----

    /// 通知的渠道：重要程度高，和别的系统一样弹出横幅（渠道建好以后重要程度归用户改，换设置要换一个渠道名）
    private static final String CHANNEL = "aureole.alerts";
    private static final int NOTIFICATION_PERMISSION_REQUEST = 0x3f00;
    /// 等用户答应通知权限的通知（Android 13 以上第一次发时先问）
    private static final HashMap<Integer, Notification> WAITING_NOTIFICATIONS = new HashMap<>();
    private static final String EXTRA_ID = "org.aureole.notification";
    private static final String EXTRA_ACTION = "org.aureole.notification.action";
    private static final String EXTRA_DATA = "org.aureole.notification.data";
    private static final String EXTRA_SESSION = "org.aureole.notification.session";
    /// 这个进程的记号：点的通知是不是这次运行发的（编号每次运行从头数，以前的运行发的同号通知可能还在通知栏里）
    private static final long SESSION = System.nanoTime() ^ System.currentTimeMillis();

    /// 发一条通知；点通知、点按钮回到应用（[`notificationOf`]）。`actions` 是按钮的文字
    public boolean aureoleNotify(int id, String title, String body, String[] actions, String data) {
        NotificationManager manager = getSystemService(NotificationManager.class);
        if (manager == null) {
            return false;
        }
        if (manager.getNotificationChannel(CHANNEL) == null) {
            manager.createNotificationChannel(new NotificationChannel(CHANNEL, getApplicationInfo().loadLabel(getPackageManager()), NotificationManager.IMPORTANCE_HIGH));
        }
        int icon = getResources().getIdentifier("ic_aureole_notification", "drawable", getPackageName());
        if (icon == 0) {
            icon = getApplicationInfo().icon != 0 ? getApplicationInfo().icon : android.R.drawable.ic_dialog_info;
        }
        Notification.Builder builder = new Notification.Builder(this, CHANNEL)
                .setSmallIcon(icon)
                .setContentTitle(title)
                .setContentText(body)
                .setStyle(new Notification.BigTextStyle().bigText(body))
                .setAutoCancel(true)
                .setContentIntent(notificationIntent(id, -1, data));
        for (int i = 0; i < actions.length; i++) {
            builder.addAction(new Notification.Action.Builder(null, actions[i], notificationIntent(id, i, data)).build());
        }
        Notification notification = builder.build();
        if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            synchronized (WAITING_NOTIFICATIONS) {
                WAITING_NOTIFICATIONS.put(id, notification);
            }
            runOnUiThread(() -> requestPermissions(new String[] {android.Manifest.permission.POST_NOTIFICATIONS}, NOTIFICATION_PERMISSION_REQUEST));
            return true;
        }
        manager.notify(id, notification);
        return true;
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(requestCode, permissions, results);
        if (requestCode == LOCATION_PERMISSION_REQUEST) {
            locationPermissionAnswered();
            return;
        }
        if (requestCode == CAMERA_PERMISSION_REQUEST) {
            cameraPermissionAnswered();
            return;
        }
        if (requestCode != NOTIFICATION_PERMISSION_REQUEST) {
            return;
        }
        boolean granted = results.length > 0 && results[0] == PackageManager.PERMISSION_GRANTED;
        NotificationManager manager = getSystemService(NotificationManager.class);
        synchronized (WAITING_NOTIFICATIONS) {
            if (granted && manager != null) {
                for (java.util.Map.Entry<Integer, Notification> entry : WAITING_NOTIFICATIONS.entrySet()) {
                    manager.notify(entry.getKey(), entry.getValue());
                }
            } else {
                Log.w("aureole", "用户没答应通知权限，" + WAITING_NOTIFICATIONS.size() + " 条通知没发");
            }
            WAITING_NOTIFICATIONS.clear();
        }
    }

    /// 点了通知（`action` 是 -1）或第几个按钮：回到这个活动，带着编号和数据
    private PendingIntent notificationIntent(int id, int action, String data) {
        Intent intent = new Intent(this, AureoleActivity.class)
                .setAction("org.aureole.NOTIFICATION." + id + "." + action)
                .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
                .putExtra(EXTRA_ID, id)
                .putExtra(EXTRA_ACTION, action)
                .putExtra(EXTRA_DATA, data)
                .putExtra(EXTRA_SESSION, SESSION);
        return PendingIntent.getActivity(this, id * 8 + action + 1, intent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    /// 带着通知来的：交给框架（这次运行发的交给发时的回调，以前的运行发的交给 `App::on_open`），收起那条通知
    private void notificationOf(Intent intent) {
        if (intent == null || !intent.hasExtra(EXTRA_ID)) {
            return;
        }
        int id = intent.getIntExtra(EXTRA_ID, 0);
        int action = intent.getIntExtra(EXTRA_ACTION, -1);
        String data = intent.getStringExtra(EXTRA_DATA);
        intent.removeExtra(EXTRA_ID);
        NotificationManager manager = getSystemService(NotificationManager.class);
        if (manager != null) {
            manager.cancel(id);
        }
        nativeNotification(id, action, data != null ? data : "", intent.getLongExtra(EXTRA_SESSION, 0) == SESSION);
    }

    // ---- 画面所在的视图 ----

    static final class AureoleView extends SurfaceView implements SurfaceHolder.Callback {
        boolean textActive;
        int inputType = InputType.TYPE_CLASS_TEXT;
        int imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI;

        AureoleView(Context context) {
            super(context);
            getHolder().addCallback(this);
            setFocusable(true);
            setFocusableInTouchMode(true);
            setOnApplyWindowInsetsListener((v, insets) -> {
                if (isCurrent(getContext())) {
                    sendInsets(insets);
                }
                return insets;
            });
            if (Build.VERSION.SDK_INT >= 30) {
                // 软键盘弹出、收起的动画里每一帧都交高度，让开的内容跟着键盘走
                setWindowInsetsAnimationCallback(new WindowInsetsAnimation.Callback(WindowInsetsAnimation.Callback.DISPATCH_MODE_CONTINUE_ON_SUBTREE) {
                    @Override
                    public WindowInsets onProgress(WindowInsets insets, List<WindowInsetsAnimation> animations) {
                        if (isCurrent(getContext())) {
                            sendInsets(insets);
                        }
                        return insets;
                    }
                });
            }
        }

        @SuppressWarnings("deprecation")
        private static void sendInsets(WindowInsets insets) {
            if (Build.VERSION.SDK_INT >= 30) {
                android.graphics.Insets bars = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                android.graphics.Insets ime = insets.getInsets(WindowInsets.Type.ime());
                nativeInsets(bars.top, bars.right, bars.bottom, bars.left, ime.bottom);
            } else {
                nativeInsets(insets.getSystemWindowInsetTop(), insets.getSystemWindowInsetRight(), insets.getStableInsetBottom(),
                        insets.getSystemWindowInsetLeft(), Math.max(0, insets.getSystemWindowInsetBottom() - insets.getStableInsetBottom()));
            }
        }

        // 回调都在 UI 线程。系统可在旧活动的销毁回调前装好另一个同地址的表面。
        private static long nextGeneration;
        private long generation;
        private int retries;
        private int width, height;
        private final Runnable retrySurface = this::deliverSurface;
        private static final int[] RETRY_MS = {16, 50, 150, 500};

        @Override
        public void surfaceCreated(SurfaceHolder holder) {
            generation = ++nextGeneration;
        }

        @Override
        public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {
            removeCallbacks(retrySurface);
            this.width = width;
            this.height = height;
            retries = 0;
            deliverSurface();
        }

        private void deliverSurface() {
            if (generation == 0 || !isCurrent(getContext()) || width <= 0 || height <= 0) return;
            Surface surface = getHolder().getSurface();
            if (surface.isValid() && nativeSurfaceChanged(generation, surface, width, height)) return;
            if (retries < RETRY_MS.length) {
                postDelayed(retrySurface, RETRY_MS[retries++]);
            } else {
                android.util.Log.w("Aureole", "Surface unavailable after retries");
            }
        }

        @Override
        public void surfaceDestroyed(SurfaceHolder holder) {
            removeCallbacks(retrySurface);
            long ended = generation;
            generation = 0;
            if (ended != 0) nativeSurfaceDestroyed(ended);
        }

        // UI 线程写入，JNI 在方法返回前复制这一批。每根手指依次存编号和两个坐标。
        private final float[] points = new float[32 * 3];

        @Override
        public boolean onTouchEvent(MotionEvent event) {
            if (!isCurrent(getContext())) return false;
            int action = event.getActionMasked();
            switch (action) {
                case MotionEvent.ACTION_DOWN:
                case MotionEvent.ACTION_POINTER_DOWN:
                    sendPointer(event, 0, event.getActionIndex());
                    break;
                case MotionEvent.ACTION_UP:
                case MotionEvent.ACTION_POINTER_UP:
                    sendPointer(event, 2, event.getActionIndex());
                    break;
                case MotionEvent.ACTION_MOVE:
                    sendAll(event, 1);
                    break;
                case MotionEvent.ACTION_CANCEL:
                    sendAll(event, 3);
                    break;
                default:
                    return false;
            }
            return true;
        }

        private void sample(MotionEvent event, int index, int offset) {
            points[offset] = event.getPointerId(index);
            points[offset + 1] = event.getX(index);
            points[offset + 2] = event.getY(index);
        }

        private void sendPointer(MotionEvent event, int phase, int index) {
            sample(event, index, 0);
            nativeTouch(phase, 1, points);
        }

        private void sendAll(MotionEvent event, int phase) {
            int count = event.getPointerCount();
            if (phase == 3 || count > points.length / 3) {
                nativeTouch(3, 0, points);
                return;
            }
            for (int i = 0; i < count; i++) sample(event, i, 3 * i);
            nativeTouch(phase, count, points);
        }

        private static boolean sendKey(boolean down, KeyEvent event) {
            return nativeKey(down, event.getKeyCode(), event.getUnicodeChar(event.getMetaState()), event.getMetaState(), event.getRepeatCount());
        }

        @Override
        public boolean onKeyDown(int code, KeyEvent event) {
            if (code == KeyEvent.KEYCODE_BACK) {
                return super.onKeyDown(code, event);
            }
            return sendKey(true, event) || super.onKeyDown(code, event);
        }

        @Override
        public boolean onKeyUp(int code, KeyEvent event) {
            if (code == KeyEvent.KEYCODE_BACK) {
                return super.onKeyUp(code, event);
            }
            return sendKey(false, event) || super.onKeyUp(code, event);
        }

        @Override
        public boolean onCheckIsTextEditor() {
            return textActive;
        }

        private AureoleInputConnection connection;

        @Override
        public InputConnection onCreateInputConnection(EditorInfo out) {
            connection = null;
            if (!textActive || !isCurrent(getContext())) {
                return null;
            }
            long session = nativeImeSession();
            if (session == 0) return null;
            out.inputType = inputType;
            out.imeOptions = imeOptions;
            int[] state = nativeImeState(session);
            if (state == null) return null;
            out.initialSelStart = state[0];
            out.initialSelEnd = state[1];
            if (Build.VERSION.SDK_INT >= 30) {
                String text = nativeImeText(session);
                if (text != null) out.setInitialSurroundingText(text);
            }
            connection = new AureoleInputConnection(this, session);
            return connection;
        }
    }

    // ---- 输入法连接：问的、改的都转给框架里的文字快照 ----

    static final class AureoleInputConnection extends BaseInputConnection {
        private final AureoleView view;
        private final InputMethodManager imm;
        private int batch;

        private final long session;

        AureoleInputConnection(AureoleView view, long session) {
            super(view, false);
            this.session = session;
            this.view = view;
            this.imm = (InputMethodManager) view.getContext().getSystemService(Context.INPUT_METHOD_SERVICE);
        }

        // restartInput 和关闭不是同步的，旧连接不能再读写新编辑器的快照。
        private boolean active() {
            return view.connection == this && view.textActive && isCurrent(view.getContext());
        }

        /// 输入法改了文字以后回报新的选区和组字范围（一批改动的话等这一批改完）。
        /// 有的输入法（比如微信输入法）等不到回报，会当编辑器没跟上，把正在组的字直接提交
        private boolean edited(boolean ok) {
            if (batch == 0) {
                report();
            }
            return ok;
        }

        private void report() {
            if (!active()) return;
            int[] state = nativeImeState(session);
            if (state != null) {
                imm.updateSelection(view, state[0], state[1], state[2], state[3]);
            }
        }

        @Override
        public boolean beginBatchEdit() {
            if (!active()) return false;
            batch++;
            return true;
        }

        @Override
        public boolean endBatchEdit() {
            if (!active()) return false;
            if (batch > 0 && --batch == 0) {
                report();
            }
            return batch > 0;
        }

        @Override
        public void closeConnection() {
            if (view.connection == this) view.connection = null;
            batch = 0;
            super.closeConnection();
        }

        private static String orEmpty(String text) {
            return text != null ? text : "";
        }

        @Override
        public boolean commitText(CharSequence text, int newCursorPosition) {
            if (!active()) return false;
            return edited(nativeImeCommit(session, text.toString()));
        }

        @Override
        public boolean setComposingText(CharSequence text, int newCursorPosition) {
            if (!active()) return false;
            return edited(nativeImeCompose(session, text.toString()));
        }

        @Override
        public boolean finishComposingText() {
            if (!active()) return false;
            nativeImeFinish(session);
            return edited(true);
        }

        @Override
        public boolean deleteSurroundingText(int before, int after) {
            if (!active() || before < 0 || after < 0) return false;
            return edited(nativeImeDelete(session, before, after, false));
        }

        @Override
        public boolean deleteSurroundingTextInCodePoints(int before, int after) {
            if (!active() || before < 0 || after < 0) return false;
            return edited(nativeImeDelete(session, before, after, true));
        }

        @Override
        public boolean setSelection(int start, int end) {
            if (!active()) return false;
            return edited(nativeImeSelect(session, start, end));
        }

        @Override
        public boolean setComposingRegion(int start, int end) {
            if (!active()) return false;
            return edited(nativeImeRegion(session, start, end));
        }

        @Override
        public CharSequence getTextBeforeCursor(int n, int flags) {
            if (!active()) return null;
            return orEmpty(nativeImeTextBefore(session, n));
        }

        @Override
        public CharSequence getTextAfterCursor(int n, int flags) {
            if (!active()) return null;
            return orEmpty(nativeImeTextAfter(session, n));
        }

        @Override
        public CharSequence getSelectedText(int flags) {
            if (!active()) return null;
            return nativeImeSelectedText(session);
        }

        @Override
        public int getCursorCapsMode(int reqModes) {
            if (!active()) return 0;
            String before = orEmpty(nativeImeTextBefore(session, 1024));
            return TextUtils.getCapsMode(before, before.length(), reqModes);
        }

        @Override
        public ExtractedText getExtractedText(ExtractedTextRequest request, int flags) {
            if (!active()) return null;
            String text = nativeImeText(session);
            int[] state = nativeImeState(session);
            if (text == null || state == null) {
                return null;
            }
            ExtractedText out = new ExtractedText();
            out.text = text;
            out.startOffset = 0;
            out.partialStartOffset = -1;
            out.partialEndOffset = -1;
            out.selectionStart = state[0];
            out.selectionEnd = state[1];
            return out;
        }

        @Override
        public boolean performEditorAction(int actionCode) {
            if (!active()) return false;
            return nativeImeEnter(session);
        }

        /// 有的输入法不改文字，直接发删除键、回车键
        @Override
        public boolean sendKeyEvent(KeyEvent event) {
            if (!active()) return false;
            int code = event.getKeyCode();
            if (code == KeyEvent.KEYCODE_DEL || code == KeyEvent.KEYCODE_ENTER || code == KeyEvent.KEYCODE_NUMPAD_ENTER) {
                if (event.getAction() == KeyEvent.ACTION_DOWN) {
                    if (code == KeyEvent.KEYCODE_DEL) {
                        edited(nativeImeBackspace(session));
                    } else {
                        nativeImeEnter(session);
                    }
                }
                return true;
            }
            return super.sendKeyEvent(event);
        }
    }
}
