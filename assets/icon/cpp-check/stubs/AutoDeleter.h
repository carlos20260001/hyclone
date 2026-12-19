#ifndef STUB_AUTO_DELETER_H
#define STUB_AUTO_DELETER_H
template<typename T>
class ObjectDeleter {
public:
	ObjectDeleter(T* object) : fObject(object) {}
	~ObjectDeleter() { delete fObject; }
	void Detach() { fObject = 0; }
private:
	T* fObject;
};
#endif
